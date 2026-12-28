// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::{HashMap, HashSet};

#[cxx::bridge(namespace = "net::throughput_policy")]
mod ffi {
    struct HttpRtt {
        available: bool,
        micros: i64,
    }

    struct WindowSample {
        eligible: bool,
        check_hanging: bool,
        bits: i64,
        duration_us: i64,
        cwnd_multiplier: f64,
    }

    struct Observation {
        available: bool,
        downstream_kbps: i32,
    }

    extern "Rust" {
        type Analyzer;
        fn new_analyzer(connection_time_us: i64) -> Box<Analyzer>;
        fn disabled(self: &Analyzer) -> bool;
        fn tracking(self: &Analyzer) -> bool;
        fn active_requests(self: &Analyzer) -> usize;
        fn prepare_start(
            self: &mut Analyzer,
            id: usize,
            private_host: bool,
            request_creation_us: i64,
            is_get: bool,
        ) -> bool;
        fn track_request(
            self: &mut Analyzer,
            id: usize,
            start_us: i64,
            bits: i64,
            min_requests: usize,
        );
        fn bytes_read(self: &mut Analyzer, id: usize, time_us: i64);
        fn should_complete(self: &Analyzer, id: usize) -> bool;
        fn complete(self: &mut Analyzer, id: usize, min_requests: usize) -> bool;
        fn erase_hanging(
            self: &mut Analyzer,
            id: usize,
            now_us: i64,
            rtt: HttpRtt,
            rtt_multiplier: i32,
            min_duration_us: i64,
        );
        fn can_start_window(self: &Analyzer, min_requests: usize) -> bool;
        fn start_window(self: &mut Analyzer, time_us: i64, bits: i64);
        fn prepare_sample(
            self: &Analyzer,
            now_us: i64,
            bits: i64,
            small_responses: bool,
            min_transfer_bits: i64,
            cwnd_multiplier: f64,
        ) -> WindowSample;
        fn record_sample(self: &mut Analyzer, sample: WindowSample, rtt: HttpRtt) -> Observation;
        fn should_check_hanging_window(
            duration_us: i64,
            small_responses: bool,
            cwnd_multiplier: f64,
        ) -> bool;
        fn is_hanging_window(
            bits: i64,
            duration_us: i64,
            cwnd_multiplier: f64,
            rtt: HttpRtt,
        ) -> bool;
        fn connection_changed(self: &mut Analyzer);
        fn set_connection_time(self: &mut Analyzer, time_us: i64);
        fn set_allow_localhost(self: &mut Analyzer, allow: bool);

        type SocketTiming;
        fn new_socket_timing(
            min_interval_us: i64,
            allow_private_rtt: bool,
            is_quic: bool,
        ) -> Box<SocketTiming>;
        fn should_notify(self: &SocketTiming, now_us: i64, estimator_allows: bool) -> bool;
        fn accept_rtt(self: &mut SocketTiming, rtt_us: i64) -> bool;
        fn did_notify(self: &mut SocketTiming, now_us: i64);
    }
}

const SECOND_US: i64 = 1_000_000;
const MAX_REQUESTS: usize = 300;
const INITIAL_CWND_BITS: f64 = 120_000.0;

struct Window {
    start_us: i64,
    start_bits: i64,
}

#[derive(Default)]
struct Analyzer {
    // The request address is an identity token. Rust never dereferences it.
    requests: HashMap<usize, i64>,
    degrading: HashSet<usize>,
    window: Option<Window>,
    connection_time_us: i64,
    last_hanging_check_us: i64,
    disabled: bool,
    allow_localhost: bool,
}

fn new_analyzer(connection_time_us: i64) -> Box<Analyzer> {
    Box::new(Analyzer { connection_time_us, ..Analyzer::default() })
}

impl Analyzer {
    fn disabled(&self) -> bool {
        self.disabled
    }

    fn tracking(&self) -> bool {
        debug_assert!(self.window.is_none() || self.degrading.is_empty());
        self.window.is_some()
    }

    fn active_requests(&self) -> usize {
        self.requests.len()
    }

    // Returns whether to check for hanging requests before tracking this GET.
    fn prepare_start(
        &mut self,
        id: usize,
        private_host: bool,
        creation_us: i64,
        is_get: bool,
    ) -> bool {
        if (private_host && !self.allow_localhost) || creation_us < self.connection_time_us {
            self.degrading.insert(id);
            self.bound_requests();
            self.window = None;
            return false;
        }
        is_get
    }

    fn track_request(&mut self, id: usize, start_us: i64, bits: i64, min_requests: usize) {
        self.requests.insert(id, start_us);
        self.bound_requests();
        if self.can_start_window(min_requests) {
            self.start_window(start_us, bits);
        }
    }

    fn bytes_read(&mut self, id: usize, time_us: i64) {
        if let Some(last_read) = self.requests.get_mut(&id) {
            *last_read = time_us;
        }
    }

    fn should_complete(&self, id: usize) -> bool {
        !self.disabled && (self.requests.contains_key(&id) || self.degrading.contains(&id))
    }

    // Returns whether the native caller needs to capture a new window baseline.
    fn complete(&mut self, id: usize, min_requests: usize) -> bool {
        if self.degrading.remove(&id) {
            // A request can appear in both collections (see crbug.com/849604).
            debug_assert!(self.window.is_none());
            self.requests.remove(&id);
        } else if self.requests.remove(&id).is_some() {
            if self.requests.len() < min_requests {
                self.window = None;
            }
            return false;
        }
        self.can_start_window(min_requests)
    }

    fn erase_hanging(
        &mut self,
        id: usize,
        now_us: i64,
        rtt: ffi::HttpRtt,
        rtt_multiplier: i32,
        min_duration_us: i64,
    ) {
        let rtt_us = rtt.or(60 * SECOND_US);
        let threshold_us = rtt_us.saturating_mul(i64::from(rtt_multiplier)).max(min_duration_us);
        let is_hanging = |last_read_us| now_us.saturating_sub(last_read_us) >= threshold_us;

        let before = self.requests.len();
        if self.requests.get(&id).is_some_and(|&last_read| is_hanging(last_read)) {
            self.requests.remove(&id);
        }
        // Check the reported request every time, but scan all requests at most once a second.
        if now_us.saturating_sub(self.last_hanging_check_us) >= SECOND_US {
            self.last_hanging_check_us = now_us;
            self.requests.retain(|_, last_read| !is_hanging(*last_read));
        }
        if self.requests.len() != before {
            self.window = None;
        }
    }

    fn can_start_window(&self, min_requests: usize) -> bool {
        !self.disabled
            && self.degrading.is_empty()
            && self.window.is_none()
            && self.requests.len() >= min_requests
    }

    fn start_window(&mut self, time_us: i64, bits: i64) {
        // A null native TimeTicks is also the inactive-window sentinel.
        self.window = (time_us != 0).then_some(Window { start_us: time_us, start_bits: bits });
    }

    fn prepare_sample(
        &self,
        now_us: i64,
        bits: i64,
        small_responses: bool,
        min_transfer_bits: i64,
        cwnd_multiplier: f64,
    ) -> ffi::WindowSample {
        let window = self.window.as_ref().expect("sampling requires an active window");
        let delta_bits = bits.wrapping_sub(window.start_bits);
        debug_assert!(now_us >= window.start_us);
        debug_assert!(delta_bits >= 0);
        let duration_us = now_us.saturating_sub(window.start_us);
        let eligible = small_responses || delta_bits >= min_transfer_bits;
        ffi::WindowSample {
            eligible,
            check_hanging: eligible
                && should_check_hanging_window(duration_us, small_responses, cwnd_multiplier),
            bits: delta_bits,
            duration_us,
            cwnd_multiplier,
        }
    }

    fn record_sample(&mut self, sample: ffi::WindowSample, rtt: ffi::HttpRtt) -> ffi::Observation {
        self.window = None;
        if sample.check_hanging
            && is_hanging_window(sample.bits, sample.duration_us, sample.cwnd_multiplier, rtt)
        {
            self.requests.clear();
            return ffi::Observation { available: false, downstream_kbps: 0 };
        }

        let hz = SECOND_US as f64 / delta_as_double(sample.duration_us);
        let kbps = (sample.bits as f64 * hz / 1000.0).ceil();
        // Float-to-int casts saturate and yield zero for NaN, as ClampCeil does.
        ffi::Observation { available: true, downstream_kbps: kbps as i32 }
    }

    fn connection_changed(&mut self) {
        self.degrading.extend(self.requests.drain().map(|(id, _)| id));
        self.bound_requests();
        self.window = None;
    }

    fn set_connection_time(&mut self, time_us: i64) {
        self.connection_time_us = time_us;
    }

    fn set_allow_localhost(&mut self, allow: bool) {
        self.allow_localhost = allow;
    }

    fn bound_requests(&mut self) {
        if self.degrading.len() > MAX_REQUESTS {
            // Once an accuracy-degrading request is lost, measurements stay disabled.
            self.degrading.clear();
            self.disabled = true;
            self.window = None;
            self.requests.clear();
        } else if self.requests.len() > MAX_REQUESTS {
            self.window = None;
            self.requests.clear();
        }
    }
}

impl ffi::HttpRtt {
    fn or(&self, default_us: i64) -> i64 {
        if self.available {
            self.micros
        } else {
            default_us
        }
    }
}

fn delta_as_double(micros: i64) -> f64 {
    match micros {
        i64::MAX => f64::INFINITY,
        i64::MIN => f64::NEG_INFINITY,
        _ => micros as f64,
    }
}

fn should_check_hanging_window(
    duration_us: i64,
    small_responses: bool,
    cwnd_multiplier: f64,
) -> bool {
    // Written as a <= comparison to match the native guard for NaN multipliers.
    if cwnd_multiplier <= 0.0 {
        return false;
    }
    !small_responses && duration_us > 0
}

fn is_hanging_window(bits: i64, duration_us: i64, cwnd_multiplier: f64, rtt: ffi::HttpRtt) -> bool {
    let rtt_us = rtt.or(10 * SECOND_US);
    let rtt = delta_as_double(rtt_us);
    let duration = delta_as_double(duration_us);
    assert!(!(rtt.is_infinite() && duration.is_infinite()));
    // Compare the integral number of bits the window would receive in one HTTP RTT.
    let bits_per_rtt = (bits as f64 * (rtt / duration)) as usize;
    (bits_per_rtt as f64) < INITIAL_CWND_BITS * cwnd_multiplier
}

struct SocketTiming {
    min_interval_us: i64,
    allow_private_rtt: bool,
    skip_first_quic_rtt: bool,
    last_notification_us: i64,
}

fn new_socket_timing(
    min_interval_us: i64,
    allow_private_rtt: bool,
    is_quic: bool,
) -> Box<SocketTiming> {
    Box::new(SocketTiming {
        min_interval_us,
        allow_private_rtt,
        skip_first_quic_rtt: is_quic,
        last_notification_us: 0,
    })
}

impl SocketTiming {
    fn should_notify(&self, now_us: i64, estimator_allows: bool) -> bool {
        estimator_allows || now_us.saturating_sub(self.last_notification_us) >= self.min_interval_us
    }

    fn accept_rtt(&mut self, rtt_us: i64) -> bool {
        // TCP can report an invalid RTT as one microsecond.
        if !self.allow_private_rtt && rtt_us <= 1 {
            return false;
        }
        // The first QUIC sample can be synthetic.
        !std::mem::take(&mut self.skip_first_quic_rtt)
    }

    fn did_notify(&mut self, now_us: i64) {
        self.last_notification_us = now_us;
    }
}
