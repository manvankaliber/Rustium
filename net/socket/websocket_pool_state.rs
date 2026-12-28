// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

mod websocket_endpoint_state;

// Owns WebSocket pool handout, flush and posted-callback bookkeeping. IDs are
// opaque integer identities only; native code owns all handles and callbacks.
#[cxx::bridge(namespace = "net::websocket_pool")]
mod ffi {
    extern "Rust" {
        type State;
        fn new_state() -> Box<State>;
        fn is_flushing(self: &State) -> bool;
        fn set_flushing(self: &mut State, flushing: bool);
        fn handout(self: &mut State);
        fn release(self: &mut State) -> bool;
        fn handed_out(self: &State) -> usize;
        fn post_callback(self: &mut State, id: usize) -> bool;
        fn take_callback(self: &mut State, id: usize) -> bool;
        fn has_callback(self: &State, id: usize) -> bool;
    }
}
use std::collections::BTreeSet;
pub struct State {
    flushing: bool,
    handed_out: usize,
    callbacks: BTreeSet<usize>,
}
fn new_state() -> Box<State> {
    Box::new(State { flushing: false, handed_out: 0, callbacks: BTreeSet::new() })
}
impl State {
    fn is_flushing(&self) -> bool {
        self.flushing
    }
    fn set_flushing(&mut self, flushing: bool) {
        self.flushing = flushing;
    }
    fn handout(&mut self) {
        self.handed_out = self.handed_out.wrapping_add(1);
    }
    fn release(&mut self) -> bool {
        if self.handed_out == 0 {
            return false;
        }
        self.handed_out -= 1;
        true
    }
    fn handed_out(&self) -> usize {
        self.handed_out
    }
    fn post_callback(&mut self, id: usize) -> bool {
        self.callbacks.insert(id)
    }
    fn take_callback(&mut self, id: usize) -> bool {
        self.callbacks.remove(&id)
    }
    fn has_callback(&self, id: usize) -> bool {
        self.callbacks.contains(&id)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callbacks_cancel_and_do_not_fire_twice() {
        let mut s = new_state();
        assert!(s.post_callback(42));
        assert!(!s.post_callback(42));
        assert!(s.has_callback(42));
        assert!(s.take_callback(42));
        assert!(!s.take_callback(42));
        assert!(s.post_callback(42));
    }
    #[test]
    fn handouts_and_flush_do_not_change_each_other() {
        let mut s = new_state();
        assert!(!s.release());
        s.handout();
        s.handout();
        s.set_flushing(true);
        assert!(s.is_flushing());
        assert_eq!(s.handed_out(), 2);
        assert!(s.release());
        s.set_flushing(false);
        assert_eq!(s.handed_out(), 1);
        assert!(s.release());
        assert!(!s.release());
    }
}
