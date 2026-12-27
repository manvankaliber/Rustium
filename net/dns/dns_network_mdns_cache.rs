// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::{
    collections::BTreeMap,
    ops::Bound::{Excluded, Included, Unbounded},
};

#[cxx::bridge(namespace = "net::dns_mdns_cache")]
mod ffi {
    extern "Rust" {
        type Cache;
        type Cleanup;
        fn new_cache() -> Box<Cache>;
        fn expiration(created: i64, ttl_seconds: u32) -> i64;
        fn lookup(self: &Cache, name: &[u8], rrtype: u32, discriminator: &[u8]) -> usize;
        fn upsert(
            self: &mut Cache,
            name: &[u8],
            rrtype: u32,
            discriminator: &[u8],
            expires: i64,
            goodbye: bool,
        ) -> usize;
        fn find(self: &Cache, name: &[u8], rrtype: u32, now: i64) -> Vec<usize>;
        fn remove(
            self: &mut Cache,
            name: &[u8],
            rrtype: u32,
            discriminator: &[u8],
            id: usize,
        ) -> bool;
        fn next_expiration(self: &Cache) -> i64;
        fn overfilled(self: &Cache, limit: usize) -> bool;
        fn start_cleanup(self: &Cache, now: i64, limit: usize) -> Box<Cleanup>;
        fn next_removed(self: &mut Cleanup, cache: &Cache) -> usize;
        fn erase_removed(self: &Cleanup, cache: &mut Cache, id: usize) -> bool;
        fn finish(self: &Cleanup, cache: &mut Cache);
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    name: Vec<u8>,
    rrtype: u32,
    discriminator: Vec<u8>,
}

impl Key {
    fn new(name: &[u8], rrtype: u32, discriminator: &[u8]) -> Self {
        Self { name: name.to_ascii_lowercase(), rrtype, discriminator: discriminator.to_vec() }
    }
}

struct Entry {
    id: usize,
    expires: i64,
}

struct Cache {
    entries: BTreeMap<Key, Entry>,
    next_id: usize,
    next_expiration: i64,
}

fn new_cache() -> Box<Cache> {
    Box::new(Cache { entries: BTreeMap::new(), next_id: 1, next_expiration: 0 })
}

fn expiration(created: i64, ttl_seconds: u32) -> i64 {
    if created == i64::MIN || created == i64::MAX {
        return created;
    }
    created.saturating_add(i64::from(ttl_seconds.max(1)) * 1_000_000)
}

fn earlier(current: i64, candidate: i64) -> i64 {
    if current == 0 {
        candidate
    } else {
        current.min(candidate)
    }
}

impl Cache {
    fn lookup(&self, name: &[u8], rrtype: u32, discriminator: &[u8]) -> usize {
        self.entries.get(&Key::new(name, rrtype, discriminator)).map_or(0, |entry| entry.id)
    }

    fn upsert(
        &mut self,
        name: &[u8],
        rrtype: u32,
        discriminator: &[u8],
        expires: i64,
        goodbye: bool,
    ) -> usize {
        let key = Key::new(name, rrtype, discriminator);
        if goodbye && !self.entries.contains_key(&key) {
            return 0;
        }
        let id = self.next_id;
        self.next_id = id.checked_add(1).expect("mDNS cache token exhausted");
        self.entries.insert(key, Entry { id, expires });
        self.next_expiration = earlier(self.next_expiration, expires);
        id
    }

    fn find(&self, name: &[u8], rrtype: u32, now: i64) -> Vec<usize> {
        let key = Key::new(name, rrtype, &[]);
        self.entries
            .range::<Key, _>((Included(&key), Unbounded))
            .take_while(|(other, _)| {
                other.name == key.name && (rrtype == 0 || other.rrtype == rrtype)
            })
            .filter_map(|(_, entry)| (now < entry.expires).then_some(entry.id))
            .collect()
    }

    fn remove(&mut self, name: &[u8], rrtype: u32, discriminator: &[u8], id: usize) -> bool {
        self.remove_key(&Key::new(name, rrtype, discriminator), id)
    }

    fn remove_key(&mut self, key: &Key, id: usize) -> bool {
        if self.entries.get(key).is_some_and(|entry| entry.id == id) {
            self.entries.remove(key);
            true
        } else {
            false
        }
    }

    fn next_expiration(&self) -> i64 {
        self.next_expiration
    }
    fn overfilled(&self, limit: usize) -> bool {
        self.entries.len() > limit
    }

    fn start_cleanup(&self, now: i64, limit: usize) -> Box<Cleanup> {
        let purge = self.overfilled(limit);
        Box::new(Cleanup {
            now,
            purge,
            scan: purge || now >= self.next_expiration,
            cursor: None,
            next_expiration: 0,
        })
    }
}

struct Cleanup {
    now: i64,
    purge: bool,
    scan: bool,
    cursor: Option<Key>,
    next_expiration: i64,
}

impl Cleanup {
    fn next_removed(&mut self, cache: &Cache) -> usize {
        if !self.scan {
            return 0;
        }
        let start = self.cursor.as_ref().map_or(Unbounded, Excluded);
        for (key, entry) in cache.entries.range::<Key, _>((start, Unbounded)) {
            if self.purge || self.now >= entry.expires {
                self.cursor = Some(key.clone());
                return entry.id;
            }
            self.next_expiration = earlier(self.next_expiration, entry.expires);
        }
        0
    }

    fn erase_removed(&self, cache: &mut Cache, id: usize) -> bool {
        self.cursor.as_ref().is_some_and(|key| cache.remove_key(key, id))
    }

    fn finish(&self, cache: &mut Cache) {
        if self.scan {
            // Callbacks can replace the record at the cursor with a different
            // deadline. Include any survivors the cursor did not visit.
            cache.next_expiration = cache
                .entries
                .values()
                .fold(self.next_expiration, |deadline, entry| earlier(deadline, entry.expires));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn goodbye_and_replacement_use_independent_expiration() {
        let mut cache = new_cache();
        assert_eq!(cache.upsert(b"name", 1, b"", expiration(0, 0), true), 0);
        let id = cache.upsert(b"Name", 1, b"", expiration(0, 2), false);
        assert_eq!(cache.lookup(b"name", 1, b""), id);
        let goodbye = cache.upsert(b"name", 1, b"", expiration(2, 0), true);
        assert_ne!(id, goodbye);
        assert_eq!(cache.find(b"NAME", 0, 1_000_001), [goodbye]);
        assert!(cache.find(b"name", 1, 1_000_002).is_empty());
    }

    #[test]
    fn cleanup_preserves_record_visibility_until_notification_finishes() {
        let mut cache = new_cache();
        let a = cache.upsert(b"a", 1, b"", 3, false);
        let b = cache.upsert(b"b", 1, b"", 2, false);
        let mut cleanup = cache.start_cleanup(0, 1);
        assert_eq!(cleanup.next_removed(&cache), a);
        assert_eq!(cache.lookup(b"a", 1, b""), a);
        assert!(cleanup.erase_removed(&mut cache, a));
        assert_eq!(cleanup.next_removed(&cache), b);
        assert!(cleanup.erase_removed(&mut cache, b));
        assert_eq!(cleanup.next_removed(&cache), 0);
        cleanup.finish(&mut cache);
        assert_eq!(cache.next_expiration(), 0);
    }
}
