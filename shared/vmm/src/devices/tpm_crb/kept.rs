// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the built-in TPM remembers when it has a file for it: its seeds, counters, clock and NV indexes, and
//! what a guest that sleeps had in it.
//!
//! A change is on the disk before the guest hears that its command is done. So wherever the VMM ends, killed
//! or not, the next one goes on from the last answer. With a file the TPM also keeps to the order a real one
//! wants: a start first, then everything else, and no way back to a state that wasn't saved.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use guesthouse_tpm::state::{Found, Kind, StateFile};

use super::builtin::BuiltinTpm2State;
use super::nv::{self, NvIndex};
use super::proto::*;
use super::state_file;
use super::storage::{TpmReader, push_tpm2b};

/// How far the clock may be ahead of the one in the file, in milliseconds: a bit more than an hour, as in
/// TCG's own TPM. More often would write to the disk for nothing else.
pub(super) const CLOCK_STEP: u64 = 1 << 22;
/// The first 16 PCRs hold what the machine started with, and come back after a sleep. The others don't.
const PCRS_THAT_SLEEP: usize = 16;

/// What `TPM2_Startup(STATE)` brings back.
#[derive(Clone, PartialEq)]
pub(super) struct Asleep {
    pub(super) null_seed: [u8; 32],
    pub(super) context_key: [u8; 32],
    pub(super) context_counter: u64,
    /// The sessions whose contexts the guest keeps, each with the number of the context that is good for it.
    pub(super) saved_sessions: BTreeMap<u32, u64>,
    pub(super) pcr_update_counter: u32,
    pub(super) pcrs: [[u8; TPM_SHA256_DIGEST_SIZE]; PCRS_THAT_SLEEP],
}

/// How the guest took its leave of the TPM, if nothing came after that.
#[derive(Clone, PartialEq)]
pub(super) enum Leave {
    /// Not at all, or something changed since.
    None,
    Clear,
    State(Box<Asleep>),
}

#[derive(Clone, PartialEq)]
pub(super) struct Kept {
    pub(super) owner_seed: [u8; 32],
    pub(super) endorsement_seed: [u8; 32],
    pub(super) platform_seed: [u8; 32],
    pub(super) reset_count: u32,
    pub(super) restart_count: u32,
    /// Milliseconds that the TPM has run in its life.
    pub(super) clock: u64,
    /// Up to here the clock may show what it already showed before the power failed.
    pub(super) safe_from: u64,
    pub(super) leave: Leave,
    pub(super) nv: BTreeMap<u32, NvIndex>,
}

/// With the file they go to.
pub(super) struct Keeper {
    pub(super) kept: Kept,
    /// What is on the disk for certain, with what [`Self::with`] doubts of it. After a save that failed the TPM
    /// goes on from this. The file may show something newer then, but only out of the host's cache.
    saved: Kept,
    pub(super) file: StateFile,
    /// When the clock had the value in `kept`.
    clock_at: Instant,
    /// The last change isn't on the disk. A TPM that goes on would promise what it can't keep.
    pub(super) failed: bool,
    #[cfg(test)]
    turned: u64,
}

/// Commands that change nothing a sleeping guest relies on, so its saved state stays good.
const ONLY_LOOK: &[u32] = &[
    TPM2_CC_SELF_TEST,
    TPM2_CC_SHUTDOWN,
    TPM2_CC_READ_PUBLIC,
    TPM2_CC_GET_CAPABILITY,
    TPM2_CC_GET_RANDOM,
    TPM2_CC_PCR_READ,
    TPM2_CC_READ_CLOCK,
    TPM2_CC_TEST_PARMS,
    TPM2_CC_NV_READ_PUBLIC,
];

impl Kept {
    fn new() -> io::Result<Self> {
        let mut seeds = [[0; 32]; 3];
        for seed in &mut seeds {
            crate::os::get_random_bytes(seed)?;
        }
        let [owner_seed, endorsement_seed, platform_seed] = seeds;
        Ok(Self {
            owner_seed,
            endorsement_seed,
            platform_seed,
            reset_count: 0,
            restart_count: 0,
            clock: 0,
            safe_from: 0,
            // It has shown no time yet, so it can't show one twice.
            leave: Leave::Clear,
            nv: BTreeMap::new(),
        })
    }

    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for seed in [&self.owner_seed, &self.endorsement_seed, &self.platform_seed] {
            out.extend_from_slice(seed);
        }
        out.extend_from_slice(&self.reset_count.to_be_bytes());
        out.extend_from_slice(&self.restart_count.to_be_bytes());
        out.extend_from_slice(&self.clock.to_be_bytes());
        out.extend_from_slice(&self.safe_from.to_be_bytes());
        match &self.leave {
            Leave::None => out.push(0),
            Leave::Clear => out.push(1),
            Leave::State(asleep) => {
                out.push(2);
                out.extend_from_slice(&asleep.null_seed);
                out.extend_from_slice(&asleep.context_key);
                out.extend_from_slice(&asleep.context_counter.to_be_bytes());
                out.push(asleep.saved_sessions.len() as u8);
                for (session, number) in &asleep.saved_sessions {
                    out.extend_from_slice(&session.to_be_bytes());
                    out.extend_from_slice(&number.to_be_bytes());
                }
                out.extend_from_slice(&asleep.pcr_update_counter.to_be_bytes());
                asleep.pcrs.iter().for_each(|pcr| out.extend_from_slice(pcr));
            }
        }
        out.extend_from_slice(&(self.nv.len() as u32).to_be_bytes());
        for (handle, index) in &self.nv {
            out.extend_from_slice(&handle.to_be_bytes());
            out.extend_from_slice(&index.attributes.to_be_bytes());
            push_tpm2b(&mut out, &index.auth);
            push_tpm2b(&mut out, &index.data);
        }
        out
    }

    /// The hash in the file was right, so anything else than what [`Self::encode`] writes for a TPM within its
    /// limits is a mistake here, or somebody made the file by hand.
    pub(super) fn decode(bytes: &[u8]) -> io::Result<Self> {
        let mut r = TpmReader::new(bytes);
        let kept = Self::read(&mut r).ok().filter(|_| r.remaining() == 0);
        kept.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "what is in it makes no sense"))
    }

    fn read(r: &mut TpmReader<'_>) -> Result<Self, u32> {
        fn seed(r: &mut TpmReader<'_>) -> Result<[u8; 32], u32> {
            r.read_bytes(32)?.try_into().map_err(|_| TPM_RC_SIZE)
        }
        let (owner_seed, endorsement_seed, platform_seed) = (seed(r)?, seed(r)?, seed(r)?);
        let (reset_count, restart_count) = (r.read_u32()?, r.read_u32()?);
        let (clock, safe_from) = (r.read_u64()?, r.read_u64()?);
        let leave = match r.read_u8()? {
            0 => Leave::None,
            1 => Leave::Clear,
            2 => {
                let (null_seed, context_key) = (seed(r)?, seed(r)?);
                let context_counter = r.read_u64()?;
                let mut saved_sessions = BTreeMap::new();
                for _ in 0..r.read_u8()? {
                    let (session, number) = (r.read_u32()?, r.read_u64()?);
                    let known = [TPM_HT_HMAC_SESSION, TPM_HT_POLICY_SESSION].contains(&(session >> 24));
                    if !known || number > context_counter || saved_sessions.insert(session, number).is_some()
                    {
                        return Err(TPM_RC_VALUE);
                    }
                }
                if saved_sessions.len() > TPM_MAX_ACTIVE_SESSIONS {
                    return Err(TPM_RC_VALUE);
                }
                let pcr_update_counter = r.read_u32()?;
                let mut pcrs = [[0; 32]; PCRS_THAT_SLEEP];
                for pcr in &mut pcrs {
                    *pcr = seed(r)?;
                }
                Leave::State(Box::new(Asleep {
                    null_seed,
                    context_key,
                    context_counter,
                    saved_sessions,
                    pcr_update_counter,
                    pcrs,
                }))
            }
            _ => return Err(TPM_RC_VALUE),
        };
        let mut nv = BTreeMap::new();
        for _ in 0..r.read_u32()? {
            let handle = r.read_u32()?;
            let attributes = r.read_u32()?;
            let index =
                NvIndex { attributes, auth: r.read_tpm2b()?.to_vec(), data: r.read_tpm2b()?.to_vec() };
            index.check()?;
            let fits = handle >> 24 == TPM_HT_NV_INDEX && nv::has_room(&nv, index.data.len());
            if !fits || nv.insert(handle, index).is_some() {
                return Err(TPM_RC_VALUE);
            }
        }
        Ok(Self {
            owner_seed,
            endorsement_seed,
            platform_seed,
            reset_count,
            restart_count,
            clock,
            safe_from,
            leave,
            nv,
        })
    }
}

/// Makes the file at `path` for a new TPM.
pub(super) fn make(path: &Path) -> io::Result<()> {
    state_file::create(path, Kind::Builtin, &Kept::new()?.encode())
}

impl Keeper {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        state_file::open(path, Kind::Builtin).and_then(Self::with)
    }

    pub(super) fn with((file, Found { state, is_last }): (StateFile, Found)) -> io::Result<Self> {
        let mut kept = Kept::decode(&state)?;
        if !is_last {
            // A newer state may be lost. Then the guest didn't sleep where this one says so, and the clock has
            // shown a time that nobody knows any more, so it never says again that it can't repeat itself.
            kept.leave = Leave::None;
            kept.safe_from = u64::MAX;
        }
        Ok(Self {
            // The doubt too, or a save that fails would end it.
            saved: kept.clone(),
            kept,
            file,
            clock_at: Instant::now(),
            failed: false,
            #[cfg(test)]
            turned: 0,
        })
    }

    pub(super) fn clock(&self) -> u64 {
        let since = self.clock_at.elapsed().as_millis() as u64;
        #[cfg(test)]
        let since = since + self.turned;
        self.kept.clock.saturating_add(since)
    }

    #[cfg(test)]
    pub(super) fn turn_clock(&mut self, milliseconds: u64) {
        self.turned += milliseconds;
    }

    pub(super) fn set_clock(&mut self) {
        let since = self.clock_at.elapsed().as_millis() as u64;
        self.kept.clock = self.kept.clock.saturating_add(since);
        // The part of a millisecond that is left counts the next time. A guest that has much to save would have
        // a slow clock otherwise.
        self.clock_at += Duration::from_millis(since);
        #[cfg(test)]
        {
            self.kept.clock += std::mem::take(&mut self.turned);
        }
    }

    /// Has what changed on the disk when it returns.
    fn save(&mut self) -> io::Result<()> {
        if self.kept == self.saved {
            return Ok(());
        }
        self.set_clock();
        self.failed = true;
        self.file.save(&self.kept.encode())?;
        self.failed = false;
        self.saved = self.kept.clone();
        Ok(())
    }

    /// Forget a change that couldn't be saved, but not the time that has passed.
    fn back_to_saved(&mut self) {
        if self.failed {
            self.set_clock();
            self.kept = Kept { clock: self.kept.clock, ..self.saved.clone() };
            self.failed = false;
        }
    }
}

impl BuiltinTpm2State {
    /// Take over what the file says. It has the last word on these from now on.
    pub(super) fn keep_in(&mut self, keeper: Keeper) {
        self.owner_seed = keeper.kept.owner_seed;
        self.endorsement_seed = keeper.kept.endorsement_seed;
        self.platform_seed = keeper.kept.platform_seed;
        self.reset_count = keeper.kept.reset_count;
        self.restart_count = keeper.kept.restart_count;
        self.keeper = Some(keeper);
    }

    /// Run a command, and have what it changed on the disk before its answer goes out.
    pub(super) fn run(&mut self, tag: u16, cc: u32, payload: &[u8]) -> Vec<u8> {
        let Some(keeper) = &mut self.keeper else {
            return self.execute_command(tag, cc, payload);
        };
        if keeper.failed {
            return tpm2_simple_response(TPM_RC_FAILURE);
        }
        if self.started == (cc == TPM2_CC_STARTUP) {
            return tpm2_simple_response(TPM_RC_INITIALIZE);
        }
        if !ONLY_LOOK.contains(&cc) && self.started {
            keeper.kept.leave = Leave::None;
        }
        if keeper.clock() >= keeper.kept.clock.saturating_add(CLOCK_STEP) {
            keeper.set_clock();
        }
        let answer = self.execute_command(tag, cc, payload);
        let Some(keeper) = &mut self.keeper else { return answer };
        // After a shutdown the next start takes the time in the file for the last one anybody has seen.
        if cc == TPM2_CC_READ_CLOCK && keeper.kept.leave != Leave::None {
            keeper.set_clock();
        }
        if let Err(error) = keeper.save() {
            eprintln!(
                "guesthouse-vmm: the TPM's state can't be saved, so the TPM stops until the guest restarts: \
                 {error}"
            );
            return tpm2_simple_response(TPM_RC_FAILURE);
        }
        answer
    }

    /// The machine was reset. What the guest kept is as it was when it was last saved.
    pub(super) fn reset_kept(&mut self) {
        if let Some(keeper) = &mut self.keeper {
            keeper.back_to_saved();
        }
    }

    pub(super) fn start_kept(&mut self, startup_type: u16) -> Result<(), u32> {
        let mut fresh = [0; 64];
        self.fill_random(&mut fresh)?;
        let Some(keeper) = &mut self.keeper else { return Err(TPM_RC_FAILURE) };
        let resume = startup_type == TPM_SU_STATE;
        if startup_type != TPM_SU_CLEAR && !resume || resume && !matches!(keeper.kept.leave, Leave::State(_))
        {
            return Err(TPM_RC_VALUE | TPM_RC_P | 1 << 8);
        }
        keeper.set_clock();
        let kept = &mut keeper.kept;
        let leave = std::mem::replace(&mut kept.leave, Leave::None);
        if leave == Leave::None {
            kept.safe_from = kept.safe_from.max(kept.clock.saturating_add(CLOCK_STEP));
        }
        self.pcr_sha256 = [[0; TPM_SHA256_DIGEST_SIZE]; TPM_PCR_COUNT];
        // A guest that saved its state and starts from the beginning comes out of hibernation. Its saved
        // contexts go on, but not its PCRs.
        if let Leave::State(asleep) = leave {
            kept.restart_count = kept.restart_count.wrapping_add(1);
            self.null_seed = asleep.null_seed;
            self.boot_context_key = asleep.context_key;
            self.context_counter = asleep.context_counter;
            self.saved_sessions = asleep.saved_sessions;
            self.pcr_update_counter = asleep.pcr_update_counter;
            if resume {
                self.pcr_sha256[..PCRS_THAT_SLEEP].copy_from_slice(&asleep.pcrs);
            }
        } else {
            kept.reset_count = kept.reset_count.wrapping_add(1);
            kept.restart_count = 0;
            self.null_seed.copy_from_slice(&fresh[..32]);
            self.boot_context_key.copy_from_slice(&fresh[32..]);
            self.saved_sessions.clear();
            self.pcr_update_counter = 0;
        }
        (self.reset_count, self.restart_count) = (kept.reset_count, kept.restart_count);
        self.loaded_objects.clear();
        self.sessions.clear();
        self.started = true;
        Ok(())
    }

    /// The TPM goes on after this, as a real one does. Only the next change makes it void.
    pub(super) fn leave_kept(&mut self, shutdown_type: u16) {
        let leave = if shutdown_type == TPM_SU_STATE {
            let mut pcrs = [[0; TPM_SHA256_DIGEST_SIZE]; PCRS_THAT_SLEEP];
            pcrs.copy_from_slice(&self.pcr_sha256[..PCRS_THAT_SLEEP]);
            Leave::State(Box::new(Asleep {
                null_seed: self.null_seed,
                context_key: self.boot_context_key,
                context_counter: self.context_counter,
                saved_sessions: self.saved_sessions.clone(),
                pcr_update_counter: self.pcr_update_counter,
                pcrs,
            }))
        } else {
            Leave::Clear
        };
        if let Some(keeper) = &mut self.keeper {
            keeper.kept.leave = leave;
        }
    }
}
