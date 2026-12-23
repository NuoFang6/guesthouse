//! The Programs tab's readings (src/programs.rs judges them): the windows on this desktop, Windows'
//! "GPU Engine" counters for which process draws on which adapter, graphics-kernel statistics for
//! paravirtual render adapters (which those counters leave out), the adapters' names by LUID
//! (D3DKMT and DXGI), and the person's per-program graphics settings. It exists only while the tab
//! shows: the counters' query is opened when the tab opens and closed when it closes.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMT_ADAPTERINFO, D3DKMT_ADAPTERREGISTRYINFO, D3DKMT_ADAPTERTYPE, D3DKMT_CLOSEADAPTER,
    D3DKMT_ENUMADAPTERS2, D3DKMT_QUERYADAPTERINFO, D3DKMT_QUERYSTATISTICS, D3DKMT_QUERYSTATISTICS_ADAPTER,
    D3DKMT_QUERYSTATISTICS_PROCESS_NODE, D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT, D3DKMTCloseAdapter,
    D3DKMTEnumAdapters2, D3DKMTQueryAdapterInfo, D3DKMTQueryStatistics, KMTQAITYPE_ADAPTERREGISTRYINFO,
    KMTQAITYPE_ADAPTERTYPE,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LUID};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
};
use windows_sys::Win32::System::Performance::{
    PDH_HCOUNTER, PDH_MORE_DATA, PDH_RAW_COUNTER_ITEM_W, PdhAddEnglishCounterW, PdhCollectQueryData,
    PdhGetRawCounterArrayW, PdhOpenQueryW,
};
use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows_sys::core::BOOL;

use super::handles::Owned;
use super::registry::text_values;
use super::wide;
use crate::parse;
use crate::programs::{self, Luid, Program};

const PREFERENCES_KEY: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";
/// WARP, Direct3D's software renderer, which a program drawing without the GPU loads.
const SOFTWARE_DLL: &str = "d3d10warp.dll";
const SOFTWARE_NAME: &str = "Microsoft Basic Render Driver";
/// D3DKMT_ADAPTERTYPE bits from d3dkmthk.h.
const ADAPTER_RENDER: u32 = 1 << 0;
const ADAPTER_SOFTWARE: u32 = 1 << 2;
const ADAPTER_INDIRECT_DISPLAY: u32 = 1 << 6;
const ADAPTER_PARAVIRTUALIZED: u32 = 1 << 7;
/// Bounds segment and node queries per adapter even if a driver reports huge counts.
const MAX_STAT_ITEMS: u32 = 64;

struct ParavirtualAdapter {
    luid: Luid,
    segments: u32,
    nodes: u32,
}

/// The open counters, and what was learnt of each process, kept only for those still running.
pub struct Gpu {
    query: Owned,
    counter: PDH_HCOUNTER,
    adapters: HashMap<Luid, String>,
    paravirtual: Vec<ParavirtualAdapter>,
    software: HashMap<u32, bool>,
}

// SAFETY: the query is used by one thread at a time, behind the window's own state.
unsafe impl Send for Gpu {}

impl Gpu {
    pub fn open() -> Option<Gpu> {
        let mut raw = null_mut();
        // SAFETY: a live query, closed when the Gpu drops.
        if unsafe { PdhOpenQueryW(null(), 0, &mut raw) } != 0 {
            return None;
        }
        let query = Owned::query(raw)?;
        let path = wide(r"\GPU Engine(*)\Utilization Percentage");
        let mut counter = null_mut();
        // SAFETY: the path ends with a nul; the counter lives as long as its query.
        if unsafe { PdhAddEnglishCounterW(query.raw(), path.as_ptr(), 0, &mut counter) } != 0 {
            return None;
        }
        // DXGI's names first: under GPU-PV the kernel's registry names don't resolve.
        let (mut names, paravirtual) = adapters();
        names.extend(dxgi_adapters());
        Some(Gpu { query, counter, adapters: names, paravirtual, software: HashMap::new() })
    }

    /// The programs with a window now, each with the adapters it draws on.
    pub fn look(&mut self) -> Vec<Program> {
        let engines = self.engines();
        let preferences: HashMap<String, bool> = text_values(HKEY_CURRENT_USER, PREFERENCES_KEY)
            .into_iter()
            .map(|(path, data)| (path.to_lowercase(), programs::keeps_window_copy(&data)))
            .collect();
        let windows = windows();
        self.software.retain(|pid, _| windows.iter().any(|(id, _)| id == pid));
        let mut out = Vec::new();
        for (pid, title) in windows {
            let path = image_path(pid).unwrap_or_default();
            let exe = path.rsplit('\\').next().unwrap_or("").to_owned();
            let mut luids: HashSet<Luid> = engines.get(&pid).into_iter().flatten().copied().collect();
            if !self.paravirtual.is_empty()
                && let Some(process) = open_for_stats(pid)
            {
                for adapter in &self.paravirtual {
                    if !luids.contains(&adapter.luid) && process_uses_adapter(process.raw(), adapter) {
                        luids.insert(adapter.luid);
                    }
                }
            }
            let mut adapters = programs::normalize_adapters(
                luids
                    .into_iter()
                    .map(|luid| {
                        self.adapters.get(&luid).cloned().unwrap_or_else(|| "Unknown adapter".to_owned())
                    })
                    .collect(),
            );
            if adapters.is_empty()
                && *self.software.entry(pid).or_insert_with(|| loads_module(pid, SOFTWARE_DLL))
            {
                adapters.push(SOFTWARE_NAME.to_owned());
            }
            let keeps_copy = preferences.get(&path.to_lowercase()).copied().unwrap_or(false);
            out.push(Program { pid, title, exe, adapters, keeps_copy });
        }
        programs::sort(&mut out);
        out
    }

    /// Which adapters each process has a 3D engine on, from the counters' instance names.
    fn engines(&mut self) -> HashMap<u32, HashSet<Luid>> {
        let mut out: HashMap<u32, HashSet<Luid>> = HashMap::new();
        // SAFETY: the query is open.
        if unsafe { PdhCollectQueryData(self.query.raw()) } != 0 {
            return out;
        }
        let (mut bytes, mut count) = (0u32, 0u32);
        // SAFETY: first the size, then a buffer that big, aligned for the items at its start.
        let status = unsafe { PdhGetRawCounterArrayW(self.counter, &mut bytes, &mut count, null_mut()) };
        if status != PDH_MORE_DATA || bytes == 0 {
            return out;
        }
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
        let items = buffer.as_mut_ptr().cast::<PDH_RAW_COUNTER_ITEM_W>();
        if unsafe { PdhGetRawCounterArrayW(self.counter, &mut bytes, &mut count, items) } != 0 {
            return out;
        }
        // SAFETY: `count` items at the buffer's start, their names inside it.
        for item in unsafe { std::slice::from_raw_parts(items, count as usize) } {
            if item.szName.is_null() {
                continue;
            }
            let length = (0..).take_while(|&i| unsafe { *item.szName.add(i) } != 0).count();
            let name = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(item.szName, length) });
            if let Some(engine) = programs::parse_engine(&name).filter(|e| e.kind == "3D") {
                out.entry(engine.pid).or_default().insert(engine.luid);
            }
        }
        out
    }
}

/// Each adapter's name by its LUID, and the paravirtual render adapters (which Windows' GPU
/// Engine counters omit), as Windows' kernel lists them.
fn adapters() -> (HashMap<Luid, String>, Vec<ParavirtualAdapter>) {
    let mut out = HashMap::new();
    let mut paravirtual = Vec::new();
    let mut list = D3DKMT_ENUMADAPTERS2 { NumAdapters: 0, pAdapters: null_mut() };
    // SAFETY: first the count, then room for that many; each adapter opened is closed below.
    if unsafe { D3DKMTEnumAdapters2(&mut list) } < 0 || list.NumAdapters == 0 {
        return (out, paravirtual);
    }
    let mut found: Vec<D3DKMT_ADAPTERINFO> = vec![unsafe { zeroed() }; list.NumAdapters as usize];
    list.pAdapters = found.as_mut_ptr();
    if unsafe { D3DKMTEnumAdapters2(&mut list) } < 0 {
        return (out, paravirtual);
    }
    found.truncate(list.NumAdapters as usize);
    for adapter in &found {
        // SAFETY: a plain struct, filled by the query for an open adapter.
        let mut info: D3DKMT_ADAPTERREGISTRYINFO = unsafe { zeroed() };
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: adapter.hAdapter,
            Type: KMTQAITYPE_ADAPTERREGISTRYINFO,
            pPrivateDriverData: (&mut info as *mut D3DKMT_ADAPTERREGISTRYINFO).cast(),
            PrivateDriverDataSize: size_of::<D3DKMT_ADAPTERREGISTRYINFO>() as u32,
        };
        let name = if unsafe { D3DKMTQueryAdapterInfo(&mut query) } >= 0 {
            parse::wide_text(&info.AdapterString)
        } else {
            String::new()
        };
        let luid = (adapter.AdapterLuid.HighPart as u32, adapter.AdapterLuid.LowPart);
        out.insert(luid, if name.is_empty() { "Unnamed adapter".to_owned() } else { name });
        if is_paravirtual_render(adapter.hAdapter)
            && let Some((segments, nodes)) = adapter_counts(luid)
            && (segments > 0 || nodes > 0)
        {
            paravirtual.push(ParavirtualAdapter { luid, segments, nodes });
        }
        // SAFETY: opened by the enumeration.
        unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: adapter.hAdapter }) };
    }
    (out, paravirtual)
}

fn to_luid(luid: Luid) -> LUID {
    LUID { LowPart: luid.1, HighPart: luid.0 as i32 }
}

/// Whether an open adapter handle is a paravirtual hardware render adapter (not Basic Render and
/// not an indirect display adapter).
fn is_paravirtual_render(handle: u32) -> bool {
    // SAFETY: plain struct filled by the query for an open adapter handle.
    let mut kind: D3DKMT_ADAPTERTYPE = unsafe { zeroed() };
    let mut query = D3DKMT_QUERYADAPTERINFO {
        hAdapter: handle,
        Type: KMTQAITYPE_ADAPTERTYPE,
        pPrivateDriverData: (&mut kind as *mut D3DKMT_ADAPTERTYPE).cast(),
        PrivateDriverDataSize: size_of::<D3DKMT_ADAPTERTYPE>() as u32,
    };
    if unsafe { D3DKMTQueryAdapterInfo(&mut query) } < 0 {
        return false;
    }
    let bits = unsafe { kind.Anonymous.Value };
    (bits & ADAPTER_RENDER != 0)
        && (bits & ADAPTER_PARAVIRTUALIZED != 0)
        && (bits & ADAPTER_SOFTWARE == 0)
        && (bits & ADAPTER_INDIRECT_DISPLAY == 0)
}

/// An adapter's segment and node counts from graphics-kernel statistics, clamped defensively.
fn adapter_counts(luid: Luid) -> Option<(u32, u32)> {
    // SAFETY: plain struct whose result is written in place by D3DKMTQueryStatistics.
    let mut query: D3DKMT_QUERYSTATISTICS = unsafe { zeroed() };
    query.Type = D3DKMT_QUERYSTATISTICS_ADAPTER;
    query.AdapterLuid = to_luid(luid);
    if unsafe { D3DKMTQueryStatistics((&mut query as *mut D3DKMT_QUERYSTATISTICS).cast_const()) } < 0 {
        return None;
    }
    let info = unsafe { query.QueryResult.AdapterInformation };
    Some((info.NbSegments.min(MAX_STAT_ITEMS), info.NodeCount.min(MAX_STAT_ITEMS)))
}

fn open_for_stats(pid: u32) -> Option<Owned> {
    // SAFETY: handle is closed when Owned drops. Try full query access first, then limited.
    Owned::handle(unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid) })
        .or_else(|| Owned::handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) }))
}

/// Whether a process has committed memory or running time on a paravirtual render adapter.
fn process_uses_adapter(process: *mut c_void, adapter: &ParavirtualAdapter) -> bool {
    let luid = to_luid(adapter.luid);
    for segment in 0..adapter.segments {
        // SAFETY: plain struct filled in place by D3DKMTQueryStatistics.
        let mut query: D3DKMT_QUERYSTATISTICS = unsafe { zeroed() };
        query.Type = D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT;
        query.AdapterLuid = luid;
        query.hProcess = process;
        query.Anonymous.QueryProcessSegment.SegmentId = segment;
        if unsafe { D3DKMTQueryStatistics((&mut query as *mut D3DKMT_QUERYSTATISTICS).cast_const()) } < 0 {
            break;
        }
        if unsafe { query.QueryResult.ProcessSegmentInformation.BytesCommitted } > 0 {
            return true;
        }
    }
    for node in 0..adapter.nodes {
        // SAFETY: plain struct filled in place by D3DKMTQueryStatistics.
        let mut query: D3DKMT_QUERYSTATISTICS = unsafe { zeroed() };
        query.Type = D3DKMT_QUERYSTATISTICS_PROCESS_NODE;
        query.AdapterLuid = luid;
        query.hProcess = process;
        query.Anonymous.QueryProcessNode.NodeId = node;
        if unsafe { D3DKMTQueryStatistics((&mut query as *mut D3DKMT_QUERYSTATISTICS).cast_const()) } < 0 {
            break;
        }
        if unsafe { query.QueryResult.ProcessNodeInformation.RunningTime } > 0 {
            return true;
        }
    }
    false
}

/// DXGI's adapters by LUID, read once in the window's process, which is short-lived: each DXGI
/// factory costs memory a driver may keep (Wine's does), and the adapters don't change while it runs.
pub fn dxgi_adapters() -> HashMap<Luid, String> {
    static ONCE: std::sync::OnceLock<HashMap<Luid, String>> = std::sync::OnceLock::new();
    ONCE.get_or_init(read_dxgi_adapters).clone()
}

/// DXGI's adapters by LUID, with their descriptions. DXGI's objects are COM's, not in windows-sys:
/// called through their tables and released straight after.
fn read_dxgi_adapters() -> HashMap<Luid, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows_sys::core::GUID;

    // dxgi.h's IID_IDXGIFactory1.
    const FACTORY1: GUID = GUID::from_u128(0x770aae78_f26f_4dba_a829_253c83d1b387);
    // Each object's table: IUnknown's 3, IDXGIObject's 4, then IDXGIFactory's 5 before EnumAdapters1,
    // and IDXGIAdapter's 3 before GetDesc1.
    const RELEASE: usize = 2;
    const ENUM_ADAPTERS1: usize = 12;
    const GET_DESC1: usize = 10;

    #[repr(C)]
    struct Desc1 {
        description: [u16; 128],
        vendor: u32,
        device: u32,
        subsystem: u32,
        revision: u32,
        dedicated_video: usize,
        dedicated_system: usize,
        shared_system: usize,
        luid_low: u32,
        luid_high: i32,
        flags: u32,
    }
    type Create = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> i32;
    type EnumAdapters1 = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type GetDesc1 = unsafe extern "system" fn(*mut c_void, *mut Desc1) -> i32;
    type Release = unsafe extern "system" fn(*mut c_void) -> u32;
    unsafe fn entry(object: *mut c_void, index: usize) -> usize {
        // SAFETY: a live COM object, whose first word points at its table.
        unsafe { *(*(object as *const *const usize)).add(index) }
    }

    let mut out = HashMap::new();
    // dxgi.dll stays loaded once loaded: the window's renderer has it anyway, and loading and freeing
    // it again each time costs more than keeping it.
    static DXGI: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let module = *DXGI.get_or_init(|| {
        let name = wide("dxgi.dll");
        // SAFETY: only System32 is searched.
        unsafe { LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) as usize }
    });
    if module == 0 {
        return out;
    }
    // SAFETY: the name ends with a nul; the type is dxgi.h's.
    let Some(create) = (unsafe { GetProcAddress(module as _, c"CreateDXGIFactory1".as_ptr().cast()) }) else {
        return out;
    };
    let create: Create =
        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(create) };
    let mut factory: *mut c_void = null_mut();
    // SAFETY: as above; released below.
    if unsafe { create(&FACTORY1, &mut factory) } < 0 || factory.is_null() {
        return out;
    }
    for index in 0..16u32 {
        let mut adapter: *mut c_void = null_mut();
        // SAFETY: the factory's own EnumAdapters1; an error (DXGI_ERROR_NOT_FOUND) ends the list.
        let enumerate: EnumAdapters1 = unsafe { std::mem::transmute(entry(factory, ENUM_ADAPTERS1)) };
        if unsafe { enumerate(factory, index, &mut adapter) } < 0 || adapter.is_null() {
            break;
        }
        // SAFETY: a plain struct, filled by the adapter's GetDesc1; the adapter is released after.
        let mut desc: Desc1 = unsafe { zeroed() };
        unsafe {
            let describe: GetDesc1 = std::mem::transmute(entry(adapter, GET_DESC1));
            if describe(adapter, &mut desc) >= 0 {
                let name = parse::wide_text(&desc.description);
                if !name.is_empty() {
                    out.insert((desc.luid_high as u32, desc.luid_low), name);
                }
            }
            let release: Release = std::mem::transmute(entry(adapter, RELEASE));
            release(adapter);
        }
    }
    // SAFETY: made above, released once.
    unsafe {
        let release: Release = std::mem::transmute(entry(factory, RELEASE));
        release(factory);
    }
    out
}

unsafe extern "system" fn each_window(hwnd: HWND, found: LPARAM) -> BOOL {
    // SAFETY: the vector EnumWindows was handed, below; the window is Windows' own.
    let found = unsafe { &mut *(found as *mut Vec<(u32, String)>) };
    unsafe {
        if IsWindowVisible(hwnd) == 0
            || !GetWindow(hwnd, GW_OWNER).is_null()
            || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0
        {
            return 1;
        }
        let mut title = [0u16; 256];
        let length = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
        if length <= 0 {
            return 1;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != 0 && pid != GetCurrentProcessId() && !found.iter().any(|(id, _)| *id == pid) {
            found.push((pid, String::from_utf16_lossy(&title[..length as usize])));
        }
    }
    1
}

/// The programs with a window on this desktop, by process, with their first window's title.
fn windows() -> Vec<(u32, String)> {
    let mut found: Vec<(u32, String)> = Vec::new();
    // SAFETY: the callback runs before EnumWindows returns, on this thread.
    unsafe { EnumWindows(Some(each_window), &mut found as *mut Vec<(u32, String)> as LPARAM) };
    found
}

pub fn image_path(pid: u32) -> Option<String> {
    // SAFETY: closed when dropped.
    let process = Owned::handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    // SAFETY: the buffer holds `length` characters.
    (unsafe {
        QueryFullProcessImageNameW(process.raw(), PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut length)
    } != 0)
        .then(|| String::from_utf16_lossy(&buffer[..length as usize]))
}

/// Whether a process has a DLL loaded, by its file name.
fn loads_module(pid: u32, name: &str) -> bool {
    // SAFETY: the snapshot is closed when dropped.
    let Some(snapshot) = Owned::handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid) }) else {
        return false;
    };
    // SAFETY: a plain struct whose size the call checks.
    let mut entry: MODULEENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<MODULEENTRY32W>() as u32;
    let mut more = unsafe { Module32FirstW(snapshot.raw(), &mut entry) } != 0;
    while more {
        if parse::wide_text(&entry.szModule).eq_ignore_ascii_case(name) {
            return true;
        }
        more = unsafe { Module32NextW(snapshot.raw(), &mut entry) } != 0;
    }
    false
}
