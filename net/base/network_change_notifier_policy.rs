// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::network_change_notifier_policy")]
mod ffi {
    struct InterfaceInfo<'a> {
        connection_type: i32,
        friendly_name: &'a [u8],
        is_apple_link_local: bool,
    }

    enum ChangeSource {
        IpAddress,
        ConnectionType,
    }

    struct DelayParams {
        ip_address_offline_us: i64,
        ip_address_online_us: i64,
        connection_type_offline_us: i64,
        connection_type_online_us: i64,
    }

    struct PendingNotification {
        should_notify: bool,
        connection_type: i32,
    }

    struct NotificationSequence {
        types: [i32; 2],
        size: usize,
    }

    extern "Rust" {
        fn max_bandwidth_mbps(subtype: i32) -> f64;
        fn default_bandwidth_mbps(connection_type: i32) -> f64;
        fn is_cellular(connection_type: i32) -> bool;
        fn classify_interfaces(interfaces: &[InterfaceInfo<'_>], is_windows: bool) -> i32;

        type Debounce;
        fn new_debounce(delays: DelayParams) -> Box<Debounce>;
        fn on_change(self: &mut Debounce, source: ChangeSource, connection_type: i32) -> i64;
        fn pending_notification(self: &Debounce) -> PendingNotification;
        fn announce(self: &mut Debounce) -> NotificationSequence;
    }
}

const CONNECTION_UNKNOWN: i32 = 0;
const CONNECTION_2G: i32 = 3;
const CONNECTION_3G: i32 = 4;
const CONNECTION_4G: i32 = 5;
const CONNECTION_NONE: i32 = 6;
const CONNECTION_5G: i32 = 8;

const SUBTYPE_UNKNOWN: usize = 0;
const SUBTYPE_NONE: usize = 1;

// Indexed by the published NetworkChangeNotifier::ConnectionSubtype values.
const MAX_BANDWIDTH_MBPS: [f64; 33] = [
    f64::INFINITY, // SUBTYPE_UNKNOWN
    0.0,           // SUBTYPE_NONE
    f64::INFINITY, // SUBTYPE_OTHER
    0.01,          // SUBTYPE_GSM
    0.064,         // SUBTYPE_IDEN
    0.115,         // SUBTYPE_CDMA
    0.153,         // SUBTYPE_1XRTT
    0.237,         // SUBTYPE_GPRS
    0.384,         // SUBTYPE_EDGE
    2.0,           // SUBTYPE_UMTS
    2.46,          // SUBTYPE_EVDO_REV_0
    3.1,           // SUBTYPE_EVDO_REV_A
    3.6,           // SUBTYPE_HSPA
    14.7,          // SUBTYPE_EVDO_REV_B
    14.3,          // SUBTYPE_HSDPA
    14.4,          // SUBTYPE_HSUPA
    21.0,          // SUBTYPE_EHRPD
    42.0,          // SUBTYPE_HSPAP
    100.0,         // SUBTYPE_LTE
    100.0,         // SUBTYPE_LTE_ADVANCED
    1.0,           // SUBTYPE_BLUETOOTH_1_2
    3.0,           // SUBTYPE_BLUETOOTH_2_1
    24.0,          // SUBTYPE_BLUETOOTH_3_0
    1.0,           // SUBTYPE_BLUETOOTH_4_0
    10.0,          // SUBTYPE_ETHERNET
    100.0,         // SUBTYPE_FAST_ETHERNET
    1000.0,        // SUBTYPE_GIGABIT_ETHERNET
    10000.0,       // SUBTYPE_10_GIGABIT_ETHERNET
    11.0,          // SUBTYPE_WIFI_B
    54.0,          // SUBTYPE_WIFI_G
    600.0,         // SUBTYPE_WIFI_N
    1300.0,        // SUBTYPE_WIFI_AC
    7000.0,        // SUBTYPE_WIFI_AD
];

fn max_bandwidth_mbps(subtype: i32) -> f64 {
    // A negative result leaves the invalid-enum diagnostic to the native caller.
    MAX_BANDWIDTH_MBPS.get(subtype as usize).copied().unwrap_or(-1.0)
}

fn default_bandwidth_mbps(connection_type: i32) -> f64 {
    let subtype = if connection_type == CONNECTION_NONE { SUBTYPE_NONE } else { SUBTYPE_UNKNOWN };
    MAX_BANDWIDTH_MBPS[subtype]
}

fn is_cellular(connection_type: i32) -> bool {
    matches!(connection_type, CONNECTION_2G | CONNECTION_3G | CONNECTION_4G | CONNECTION_5G)
}

fn classify_interfaces(interfaces: &[ffi::InterfaceInfo<'_>], is_windows: bool) -> i32 {
    let mut candidate = None;
    for interface in interfaces {
        let name = interface.friendly_name;
        if is_windows && name == b"Teredo Tunneling Pseudo-Interface" {
            continue;
        }
        // Apple assigns link-local addresses to disconnected interfaces.
        if interface.is_apple_link_local {
            continue;
        }
        // VMware interfaces are internal. Match ASCII case-insensitively
        // without allocating a lowercased copy or requiring UTF-8.
        const VMWARE_MARKER: &[u8] = b"vmnet";
        if name
            .windows(VMWARE_MARKER.len())
            .any(|window| window.eq_ignore_ascii_case(VMWARE_MARKER))
        {
            continue;
        }

        let connection_type = interface.connection_type;
        match candidate {
            None => candidate = Some(connection_type),
            Some(previous) if previous != connection_type => return CONNECTION_UNKNOWN,
            Some(_) => {}
        }
    }
    candidate.unwrap_or(CONNECTION_NONE)
}

struct Debounce {
    delays: ffi::DelayParams,
    last_announced: Option<i32>,
    pending: i32,
}

fn new_debounce(delays: ffi::DelayParams) -> Box<Debounce> {
    Box::new(Debounce { delays, last_announced: None, pending: CONNECTION_NONE })
}

impl Debounce {
    fn on_change(&mut self, source: ffi::ChangeSource, connection_type: i32) -> i64 {
        self.pending = connection_type;
        let was_offline = self.last_announced.unwrap_or(CONNECTION_NONE) == CONNECTION_NONE;
        match (source, was_offline) {
            (ffi::ChangeSource::IpAddress, true) => self.delays.ip_address_offline_us,
            (ffi::ChangeSource::IpAddress, false) => self.delays.ip_address_online_us,
            (ffi::ChangeSource::ConnectionType, true) => self.delays.connection_type_offline_us,
            (ffi::ChangeSource::ConnectionType, false) => self.delays.connection_type_online_us,
            _ => unreachable!("unexpected network change source"),
        }
    }

    fn pending_notification(&self) -> ffi::PendingNotification {
        ffi::PendingNotification {
            // Announce the first offline state, but suppress subsequent offline duplicates.
            should_notify: self.last_announced != Some(CONNECTION_NONE)
                || self.pending != CONNECTION_NONE,
            connection_type: self.pending,
        }
    }

    fn announce(&mut self) -> ffi::NotificationSequence {
        self.last_announced = Some(self.pending);
        // Post the offline notification before an online notification so observers
        // can perform destructive actions before constructive actions.
        ffi::NotificationSequence {
            types: [CONNECTION_NONE, self.pending],
            size: if self.pending == CONNECTION_NONE { 1 } else { 2 },
        }
    }
}
