use crate::clock::adjust_by_ns;
use crate::ntp::{measure, NtpSample};

pub enum SyncReport {
    Exact {
        server: String,
        error_ns: i128,
        offset_ns: i128,
    },
    Synced {
        server: String,
        before_error_ns: i128,
        after_error_ns: i128,
        after_offset_ns: i128,
    },
    Unconfirmed {
        server: String,
        before_error_ns: i128,
        error: String,
    },
    Failed {
        server: String,
        error: String,
        /// Set when the server answered and only the clock change was refused.
        offset_ns: Option<i128>,
    },
}

pub fn perform_sync(server: &str) -> SyncReport {
    let before = match measure(server) {
        Ok(sample) => sample,
        Err(error) => {
            return SyncReport::Failed {
                server: server.to_string(),
                error: error.to_string(),
                offset_ns: None,
            };
        }
    };
    let error_ns = clock_error_ns(&before);
    // SetSystemTime only has millisecond resolution. A smaller correction
    // cannot be represented and the call itself can move the clock by about 1 ms.
    if before.offset_ns.abs() < 1_000_000 {
        return SyncReport::Exact {
            server: server.to_string(),
            error_ns,
            offset_ns: before.offset_ns,
        };
    }
    if let Err(error) = adjust_by_ns(before.offset_ns) {
        return SyncReport::Failed {
            server: server.to_string(),
            error,
            offset_ns: Some(before.offset_ns),
        };
    }
    match measure(server) {
        Ok(after) => SyncReport::Synced {
            server: server.to_string(),
            before_error_ns: error_ns,
            after_error_ns: clock_error_ns(&after),
            after_offset_ns: after.offset_ns,
        },
        Err(error) => SyncReport::Unconfirmed {
            server: server.to_string(),
            before_error_ns: error_ns,
            error: error.to_string(),
        },
    }
}

fn clock_error_ns(sample: &NtpSample) -> i128 {
    -sample.offset_ns
}
