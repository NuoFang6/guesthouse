// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A port's end on a Windows host. There is none yet, so a controller there can have no ports. It is of use
//! without them, too.

use std::io;
use std::path::Path;
use std::time::Instant;

use super::guest::HostEnd;
use crate::os::{EventPoller, PollEvent};

pub(super) enum PortSocket {}

impl PortSocket {
    pub fn bind(_path: &Path) -> io::Result<Self> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "a Windows host has no end for a serial port yet"))
    }

    pub fn has_client(&self) -> bool {
        match *self {}
    }

    pub fn client_is_gone(&self) -> bool {
        match *self {}
    }

    pub fn retry(&self) -> Option<Instant> {
        match *self {}
    }

    pub fn hang_up(&mut self, _poller: &EventPoller) {
        match *self {}
    }

    pub fn client_event(&mut self, _event: &PollEvent, _at: usize) {
        match *self {}
    }

    pub fn is_called(&self, _event: &PollEvent, _at: usize) -> bool {
        match *self {}
    }

    pub fn accept(&mut self, _poller: &EventPoller, _at: usize) {
        match *self {}
    }

    pub fn watch(&mut self, _poller: &EventPoller, _at: usize, _read: bool, _write: bool) -> io::Result<()> {
        match *self {}
    }
}

impl HostEnd for PortSocket {
    fn listens(&self) -> bool {
        match *self {}
    }

    fn write(&mut self, _bytes: &[u8]) -> Option<usize> {
        match *self {}
    }

    fn has_input(&self) -> bool {
        match *self {}
    }

    fn read(&mut self, _bytes: &mut [u8]) -> Option<usize> {
        match *self {}
    }
}
