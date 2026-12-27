// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Owns one endpoint's FIFO and delayed-release phase. Native code associates
// tokens with live waiters and invokes callbacks only after releasing Rust
// borrows. No C++ pointers are stored in Rust.
#[cxx::bridge(namespace = "net::websocket_endpoint")]
mod ffi {
    extern "Rust" {
        type Queue;
        fn new_queue() -> Box<Queue>;
        fn enqueue(self: &mut Queue) -> u64;
        fn cancel(self: &mut Queue, token: u64) -> bool;
        fn begin_delay(self: &mut Queue);
        // Returns zero when no waiter remains, otherwise transfers ownership
        // to the oldest surviving token.
        fn delayed_unlock(self: &mut Queue) -> u64;
        fn count(self: &Queue) -> usize;
    }
}
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Held,
    Delay,
    Free,
}
struct Node {
    previous: u64,
    next: u64,
}
pub struct Queue {
    phase: Phase,
    next_id: u64,
    head: u64,
    tail: u64,
    waiters: HashMap<u64, Node>,
}
fn new_queue() -> Box<Queue> {
    Box::new(Queue { phase: Phase::Held, next_id: 0, head: 0, tail: 0, waiters: HashMap::new() })
}
impl Queue {
    fn enqueue(&mut self) -> u64 {
        assert!(self.phase != Phase::Free);
        loop {
            self.next_id = self.next_id.wrapping_add(1);
            if self.next_id != 0 && !self.waiters.contains_key(&self.next_id) {
                let id = self.next_id;
                if self.tail != 0 {
                    self.waiters.get_mut(&self.tail).expect("tail is linked").next = id;
                } else {
                    self.head = id;
                }
                self.waiters.insert(id, Node { previous: self.tail, next: 0 });
                self.tail = id;
                return id;
            }
        }
    }
    fn cancel(&mut self, token: u64) -> bool {
        let Some(node) = self.waiters.remove(&token) else {
            return false;
        };
        if node.previous == 0 {
            self.head = node.next;
        } else {
            self.waiters.get_mut(&node.previous).expect("predecessor is linked").next = node.next;
        }
        if node.next == 0 {
            self.tail = node.previous;
        } else {
            self.waiters.get_mut(&node.next).expect("successor is linked").previous = node.previous;
        }
        true
    }
    fn begin_delay(&mut self) {
        assert!(self.phase == Phase::Held);
        self.phase = Phase::Delay;
    }
    fn delayed_unlock(&mut self) -> u64 {
        assert!(self.phase == Phase::Delay);
        let token = self.head;
        if token != 0 {
            assert!(self.cancel(token));
            self.phase = Phase::Held;
        } else {
            self.phase = Phase::Free;
        }
        token
    }
    fn count(&self) -> usize {
        self.waiters.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_and_new_waiters_keep_fifo_across_delays() {
        let mut q = new_queue();
        let first = q.enqueue();
        let middle = q.enqueue();
        let last = q.enqueue();
        assert!(q.cancel(middle));
        assert!(!q.cancel(middle));
        q.begin_delay();
        let late = q.enqueue();
        assert_eq!(q.delayed_unlock(), first);
        q.begin_delay();
        assert_eq!(q.delayed_unlock(), last);
        q.begin_delay();
        assert_eq!(q.delayed_unlock(), late);
        q.begin_delay();
        assert_eq!(q.delayed_unlock(), 0);
        assert_eq!(q.count(), 0);
    }
    #[test]
    fn cancelling_head_and_tail_relinks_queue() {
        let mut q = new_queue();
        let head = q.enqueue();
        let middle = q.enqueue();
        let tail = q.enqueue();
        assert!(q.cancel(head));
        assert!(q.cancel(tail));
        let next = q.enqueue();
        q.begin_delay();
        assert_eq!(q.delayed_unlock(), middle);
        q.begin_delay();
        assert_eq!(q.delayed_unlock(), next);
        q.begin_delay();
        assert_eq!(q.delayed_unlock(), 0);
    }

    #[test]
    fn tokens_do_not_collide_when_counter_wraps() {
        let mut q = new_queue();
        let first = q.enqueue();
        q.next_id = u64::MAX;
        assert_ne!(q.enqueue(), first);
    }
}
