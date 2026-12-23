// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Offloaded control-plane operations worker (`vmm-control-op`).
//!
//! Blocking barrier, removable-media and picture RPCs (`stop`, `cont`, `disc_change`, `disc_eject`,
//! `screendump`) run on this dedicated worker thread so the main [`crate::os::EventPoller`] loop keeps serving
//! `status` and `quit` without stalling even during slow vCPU barriers or bounded disc swaps.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use serde_json::Value;

use super::MAX_CLIENTS;
use super::ops::dispatch_rpc_with_fd;
use crate::os::{OwnedObject, RawObject};
use crate::traits::VmControlTarget;

pub(super) struct OpRequest {
    pub(super) client_id: u64,
    pub(super) fd: RawObject,
    pub(super) req: Value,
    pub(super) attached_fd: Option<OwnedObject>,
}

/// The control loop's end of the worker.
pub(super) struct OpSender {
    requests: mpsc::SyncSender<OpRequest>,
    /// The worker is at a `stop` of a guest that ran.
    stopping: Arc<AtomicBool>,
}

impl OpSender {
    pub(super) fn try_send(&self, request: OpRequest) -> Result<(), mpsc::TrySendError<OpRequest>> {
        self.requests.try_send(request)
    }

    /// Answers what isn't for the worker. While a `stop` waits for the disks the guest stands, and what it wrote
    /// isn't on them. Whoever gave up on the answer and asks for the status then is told neither: held, they
    /// would copy the disks, and running, nobody would let the guest go on.
    pub(super) fn answer(
        &self,
        req: &Value,
        attached_fd: Option<OwnedObject>,
        target: &dyn VmControlTarget,
    ) -> (Value, bool) {
        let (mut reply, quit) = dispatch_rpc_with_fd(req, attached_fd, target);
        if req["op"] == "status" && reply["paused"] == true && self.stopping.load(Ordering::Acquire) {
            (reply["running"], reply["paused"]) = (Value::Null, Value::Null);
        }
        (reply, quit)
    }
}

pub(super) struct PendingReply {
    pub(super) client_id: u64,
    pub(super) fd: RawObject,
    pub(super) bytes: Vec<u8>,
}

/// Returns `true` for RPCs offloaded onto `vmm-control-op` so they never block the event loop.
pub(super) fn is_offloaded_op(req: &Value) -> bool {
    matches!(
        req["op"].as_str(),
        Some(
            "stop"
                | "cont"
                | "disc_change"
                | "disc_eject"
                | "screendump"
                | "usb_list"
                | "usb_attach"
                | "usb_detach"
        )
    )
}

#[cfg(test)]
use serde_json::json;

#[test]
fn usb_operations_run_off_the_poll_loop() {
    for op in ["usb_list", "usb_attach", "usb_detach"] {
        assert!(is_offloaded_op(&json!({"op": op})));
    }
}

/// Spawn the bounded `vmm-control-op` worker thread for offloaded control RPCs.
pub(super) fn spawn_op_worker(
    target: Arc<dyn VmControlTarget>,
    stop: Arc<AtomicBool>,
    pending_replies: Arc<Mutex<Vec<PendingReply>>>,
    wake: impl Fn() + Send + 'static,
) -> io::Result<(OpSender, JoinHandle<()>)> {
    let (requests, op_rx) = mpsc::sync_channel::<OpRequest>(MAX_CLIENTS);
    let stopping = Arc::new(AtomicBool::new(false));
    let op_tx = OpSender { requests, stopping: Arc::clone(&stopping) };
    let handle = thread::Builder::new().name("vmm-control-op".into()).spawn(move || {
        while let Ok(item) = op_rx.recv() {
            if stop.load(Ordering::Acquire) {
                break;
            }
            stopping.store(item.req["op"] == "stop" && !target.status().paused, Ordering::Release);
            let (reply, _) = dispatch_rpc_with_fd(&item.req, item.attached_fd, target.as_ref());
            stopping.store(false, Ordering::Release);
            let mut bytes = reply.to_string().into_bytes();
            bytes.push(b'\n');
            pending_replies.lock().unwrap_or_else(|e| e.into_inner()).push(PendingReply {
                client_id: item.client_id,
                fd: item.fd,
                bytes,
            });
            wake();
        }
    })?;
    Ok((op_tx, handle))
}
