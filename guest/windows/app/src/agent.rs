//! The agent: runs PowerShell the host sends, on the agent's own serial port and through QEMU's user
//! network, where the gateway of that network is the only address it talks to. Each request has to
//! carry this machine's token. The host's side is `linux/app-core/src/agent.rs`. A guest from before
//! this program has a script for its agent, which serves until a start hands it over (handover.ps1).
//!
//! Scripts run in one PowerShell that lives as long as the agent ([`WORKER`]), one at a time: what a
//! script compiles or loads is there for the next, and `$PID` names that PowerShell, which a start
//! reads to see that a new agent answers. This file holds what has no Windows in it; [`windows`] the
//! rest.

use guesthouse_basics::text::{base64_decode, base64_encode};

#[cfg(windows)]
pub mod windows;

/// Where the agent finds what it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub token_file: String,
    pub host_address: String,
    pub listen_address: String,
    pub port: u16,
    pub port_path: String,
    /// Ends between requests once its program has changed, for the service to start the new one.
    pub restart_on_change: bool,
    /// Serves on a PC too, for a test: it doesn't wait for the VM's serial controller.
    pub any_machine: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            token_file: r"C:\ProgramData\Guesthouse\token.txt".into(),
            host_address: "10.0.2.2".into(),
            listen_address: "0.0.0.0".into(),
            port: 8765,
            port_path: r"\\.\Global\com.ruxn.guesthouse.agent".into(),
            restart_on_change: false,
            any_machine: false,
        }
    }
}

impl Options {
    /// The options after `agent`, as `--name value` and `--switch`. Says what it didn't take.
    pub fn parse(words: &[String]) -> Result<Self, String> {
        let mut options = Self::default();
        let mut words = words.iter();
        while let Some(word) = words.next() {
            let mut value = || words.next().cloned().ok_or_else(|| format!("{word} needs a value"));
            match word.as_str() {
                "--token-file" => options.token_file = value()?,
                "--host-address" => options.host_address = value()?,
                "--listen-address" => options.listen_address = value()?,
                "--port" => {
                    options.port = value()?.parse().map_err(|_| "--port needs a number".to_owned())?
                }
                "--port-path" => options.port_path = value()?,
                "--restart-on-change" => options.restart_on_change = true,
                "--any-machine" => options.any_machine = true,
                other => return Err(format!("{other} is not an option of the agent")),
            }
        }
        Ok(options)
    }
}

/// What a token file holds: its text without the mark some editors put first, and without spaces or
/// line ends around it, as `Get-Content -Raw` and `Trim()` gave it.
pub fn token_of(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    String::from_utf8_lossy(bytes).trim().to_owned()
}

/// The token a request is held to: what the token's file holds now, as a start may have a script put a
/// new one in it while the agent runs, or the one before when the file says nothing.
pub fn token_now(file: Option<&[u8]>, before: &str) -> String {
    file.map(token_of).filter(|token| !token.is_empty()).unwrap_or_else(|| before.to_owned())
}

/// The script a line on the network carries: `TOKEN BASE64`. Nothing for a line without this
/// machine's token, or whose script isn't Base64 of UTF-8, which is closed with no answer.
pub fn network_script(line: &str, token: &str) -> Option<String> {
    let (given, script) = line.split_once(' ')?;
    if token.is_empty() || given != token {
        return None;
    }
    Some(String::from_utf8_lossy(&base64_decode(script)?).into_owned())
}

/// The host's lines on the agent's port, each with an ID the host picks: `hello ID`, which the agent
/// says back, and `ask ID TOKEN SCRIPT`, the request as the network carries it, which the agent
/// answers with `answer ID TEXT`, what the script said in Base64, or `refused ID` for a token that
/// isn't the machine's. QEMU keeps what the host writes until the guest reads it, even when the agent
/// that would have read it went with a restart of Windows, so a request is run only when the agent
/// said hello to its ID since it opened the port, and only once.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PortState {
    /// The ID the agent last said hello to.
    pub hello: Option<String>,
}

/// What a line from the port comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortLine {
    /// A line to say back.
    Say(String),
    /// A script to run, and the ID its answer goes with.
    Run { id: String, script: String },
}

/// The most of an answer the host takes, as the network's answers are held to.
pub const PORT_MOST_ANSWER: usize = 4 * 1024 * 1024;
/// The longest line the port takes from the host: a request with a file a piece at a time is a few
/// megabytes.
pub const PORT_MOST_LINE: usize = 32 * 1024 * 1024;

/// What a line from the host comes to. `None` stands for the host's end going, which ends its
/// conversation, and for a line that is neither kind.
pub fn read_port_line(line: Option<&str>, state: &mut PortState, token: &str) -> Option<PortLine> {
    let Some(line) = line else {
        state.hello = None;
        return None;
    };
    let words: Vec<&str> = line.trim_end_matches('\r').split(' ').collect();
    let id = *words.get(1)?;
    if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    if words[0] == "hello" && words.len() == 2 {
        state.hello = Some(id.to_owned());
        return Some(PortLine::Say(format!("hello {id}")));
    }
    if words[0] != "ask" || words.len() != 4 || state.hello.as_deref() != Some(id) {
        return None;
    }
    state.hello = None;
    let script = (!token.is_empty() && words[2] == token)
        .then(|| base64_decode(words[3]).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
        .flatten();
    Some(match script {
        Some(script) => PortLine::Run { id: id.to_owned(), script },
        None => PortLine::Say(format!("refused {id}")),
    })
}

/// The line that answers request `id` with `text`, up to the most the host takes.
pub fn port_answer(id: &str, text: &str) -> String {
    let bytes = text.as_bytes();
    format!("answer {id} {}", base64_encode(&bytes[..bytes.len().min(PORT_MOST_ANSWER)]))
}

/// Cuts what the port reads into lines. A line longer than any the host sends is dropped, up to its
/// end, and so is what was half sent when the host's end goes.
#[derive(Debug)]
pub struct LineSplitter {
    partial: Vec<u8>,
    skipping: bool,
    most: usize,
}

impl LineSplitter {
    pub fn new(most: usize) -> Self {
        Self { partial: Vec::new(), skipping: false, most }
    }

    /// The whole lines in what was read, in order, without their line ends.
    pub fn push(&mut self, data: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        let mut start = 0;
        for (at, byte) in data.iter().enumerate() {
            if *byte != b'\n' {
                continue;
            }
            if !self.skipping && self.partial.len() + at - start <= self.most {
                self.partial.extend_from_slice(&data[start..at]);
                lines.push(String::from_utf8_lossy(&self.partial).trim_end_matches('\r').to_owned());
            }
            self.partial.clear();
            self.skipping = false;
            start = at + 1;
        }
        if !self.skipping {
            self.partial.extend_from_slice(&data[start..]);
        }
        if self.partial.len() > self.most {
            self.partial.clear();
            self.skipping = true;
        }
        lines
    }

    /// The host's end went.
    pub fn reset(&mut self) {
        self.partial.clear();
        self.skipping = false;
    }
}

/// The PowerShell every script runs in, given on its standard input a line each: the script in
/// Base64. It answers each with a line of its own that starts with `MARK`, which the agent picks at
/// random, then what the script said in Base64: whatever else a script has the console say goes to
/// the same output, and the mark keeps it from being taken for an answer. The script runs in a scope
/// of its own, and the basic display's name is set before each.
pub const WORKER: &str = r#"
$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'
# Vulkan won't use a display unless it looks like a remote session's, and it goes by the name. The
# key can show up after setup or on a later boot, so this looks every time. Windows reads it at boot.
function Name-Display {
    param([string]$Key)
    Get-ChildItem $Key -ea 0 | ForEach-Object { Join-Path $_.PSPath '0000' } |
        Where-Object { (Get-ItemProperty $_ -ea 0).DriverDesc -eq 'Microsoft Basic Display Adapter' } |
        ForEach-Object { Set-ItemProperty $_ DriverDesc 'Microsoft Basic Display Adapter (RDPUDD Chained DD)' }
}
function Invoke-AgentRequest([string]$AgentScript) {
    try { Invoke-Expression $AgentScript 2>&1 | Out-String -Width 220 } catch { "ERROR: $_" }
}
$agentVideoKey = 'HKLM:\SYSTEM\CurrentControlSet\Control\Video'
try { Name-Display $agentVideoKey } catch { }
$agentIn = [Console]::In
$agentOut = [Console]::Out
while ($null -ne ($agentLine = $agentIn.ReadLine())) {
    $agentText = ''
    try {
        try { Name-Display $agentVideoKey } catch { }
        $agentText = Invoke-AgentRequest ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($agentLine)))
    } catch { $agentText = "ERROR: $_" }
    $agentOut.WriteLine('MARK ' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes([string]$agentText)))
    $agentOut.Flush()
}
"#;

/// The worker with its mark in.
pub fn worker_script(mark: &str) -> String {
    WORKER.replace("'MARK ", &format!("'{mark} "))
}

/// What a line from the worker answers with, when it is the answer to a script: the line starts with
/// the mark.
pub fn worker_answer(line: &str, mark: &str) -> Option<String> {
    let rest = line.trim_end_matches(['\r', '\n']).strip_prefix(mark)?.strip_prefix(' ')?;
    Some(String::from_utf8_lossy(&base64_decode(rest)?).into_owned())
}

/// A command line's `-EncodedCommand`: the script in UTF-16 then Base64, as PowerShell takes it.
pub fn encoded_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64_encode(&bytes)
}

/// Whether an ID of a PCI device is the VM's virtio serial controller, in its transitional or its
/// modern form, as `serial-controller.cs` has it.
pub fn is_serial_controller(id: &str) -> bool {
    let id = id.to_ascii_uppercase();
    id.starts_with(r"PCI\VEN_1AF4&DEV_1003&") || id.starts_with(r"PCI\VEN_1AF4&DEV_1043&")
}

#[cfg(test)]
mod tests;
