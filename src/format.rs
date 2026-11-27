//! Clock-difference text. `error_ns` is local time minus server time:
//! positive means this computer is ahead.

pub fn format_offset(error_ns: i128) -> String {
    let sign = if error_ns >= 0 { '+' } else { '-' };
    let abs = error_ns.unsigned_abs();
    let ms_total = abs / 1_000_000;
    let millis = ms_total % 1000;
    let secs_total = ms_total / 1000;
    let seconds = secs_total % 60;
    let mins_total = secs_total / 60;
    let minutes = mins_total % 60;
    let hours = mins_total / 60;
    format!("{sign}{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
}

pub fn format_rtt(delay_ns: i128) -> String {
    if delay_ns < 1_000_000 {
        return "<1 ms".to_string();
    }
    format!("{} ms", delay_ns / 1_000_000)
}

pub fn describe_clock(error_ns: i128) -> String {
    let abs = error_ns.unsigned_abs();
    if abs < 1_000_000 {
        return "Your clock is within 1 ms.".to_string();
    }
    let direction = if error_ns > 0 { "ahead" } else { "behind" };
    if abs < 1_000_000_000 {
        let ms = abs / 1_000_000;
        return format!("Your clock is {ms} ms {direction}.");
    }
    format!("Your clock is {} {direction}.", duration_phrase(abs))
}

fn duration_phrase(abs_ns: u128) -> String {
    let total_s = abs_ns / 1_000_000_000;
    let days = total_s / 86_400;
    let hours = (total_s / 3_600) % 24;
    let minutes = (total_s / 60) % 60;
    let seconds = total_s % 60;
    let mut parts = Vec::new();
    if days > 0 {
        parts.push(unit(days, "day"));
    }
    if hours > 0 {
        parts.push(unit(hours, "hour"));
    }
    if minutes > 0 {
        parts.push(unit(minutes, "minute"));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(unit(seconds, "second"));
    }
    join_parts(&parts)
}

fn unit(count: u128, name: &str) -> String {
    if count == 1 {
        format!("1 {name}")
    } else {
        format!("{count} {name}s")
    }
}

fn join_parts(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} and {second}"),
        _ => {
            let (last, rest) = parts.split_last().unwrap();
            format!("{}, and {last}", rest.join(", "))
        }
    }
}

pub fn sync_ok(server: &str, before_error_ns: i128, after_error_ns: i128, changed: bool) -> String {
    if !changed {
        format!(
            "{} of {server}. The clock was not changed.",
            describe_clock(before_error_ns).trim_end_matches('.')
        )
    } else {
        format!(
            "Set the clock from {server}. Before, {} Now, {}",
            sentence_lower(describe_clock(before_error_ns)),
            sentence_lower(describe_clock(after_error_ns))
        )
    }
}

pub fn sync_unconfirmed(server: &str, before_error_ns: i128, error: &str) -> String {
    format!(
        "The clock was set from {server}. Before, {} The confirmation query failed: {error}",
        sentence_lower(describe_clock(before_error_ns))
    )
}

pub fn sync_failed(server: &str, error: &str) -> String {
    format!("Could not sync with {server}. {error} The clock was not changed.")
}

pub fn check_live(
    server: &str,
    stratum: u8,
    reference: &str,
    delay_ns: i128,
    version: u8,
    error_ns: i128,
    leap: u8,
) -> String {
    let leap_note = match leap {
        1 | 2 => " A leap second is pending.",
        _ => "",
    };
    format!(
        "Live. {server} responded. Stratum {stratum}, reference {reference}, round trip {}, NTP version {version}. {}{leap_note}",
        format_rtt(delay_ns),
        describe_clock(error_ns)
    )
}

pub fn check_down(server: &str, error: &str) -> String {
    format!("Not live. {server}: {error}")
}

fn sentence_lower(text: String) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offset_sign_and_width() {
        assert_eq!(format_offset(0), "+00:00:00.000");
        assert_eq!(format_offset(1_500_000_000), "+00:00:01.500");
        assert_eq!(format_offset(-90_500_000_000), "-00:01:30.500");
        assert_eq!(format_offset(3_600_000_000_000), "+01:00:00.000");
        assert_eq!(format_offset(-3_600_000_000_000 - 1_000_000), "-01:00:00.001");
    }

    #[test]
    fn hours_are_not_folded_into_minutes() {
        let text = format_offset(2 * 3_600_000_000_000 + 3 * 60_000_000_000 + 4_000_000_000);
        assert_eq!(text, "+02:03:04.000");
    }

    #[test]
    fn describe_thresholds_and_plurals() {
        assert_eq!(describe_clock(0), "Your clock is within 1 ms.");
        assert_eq!(describe_clock(999_999), "Your clock is within 1 ms.");
        assert_eq!(describe_clock(-2_000_000), "Your clock is 2 ms behind.");
        assert_eq!(describe_clock(1_000_000_000), "Your clock is 1 second ahead.");
        assert_eq!(
            describe_clock(-(60_000_000_000 + 3_000_000_000)),
            "Your clock is 1 minute and 3 seconds behind."
        );
        assert_eq!(
            describe_clock(2 * 3_600_000_000_000 + 60_000_000_000),
            "Your clock is 2 hours and 1 minute ahead."
        );
        assert_eq!(
            describe_clock(86_400_000_000_000),
            "Your clock is 1 day ahead."
        );
    }

    #[test]
    fn rtt_text() {
        assert_eq!(format_rtt(500_000), "<1 ms");
        assert_eq!(format_rtt(23_000_000), "23 ms");
    }

    #[test]
    fn status_sentences_name_the_server() {
        let exact = sync_ok("pool.ntp.org", 100_000, 100_000, false);
        assert!(exact.contains("pool.ntp.org"));
        assert!(exact.contains("not changed"));
        let fixed = sync_ok("time.cloudflare.com", -2_000_000_000, 100_000, true);
        assert!(fixed.starts_with("Set the clock from time.cloudflare.com."));
        assert!(fixed.contains("behind"));
        assert!(sync_failed("time.nist.gov", "Timed out.").contains("not changed"));
        assert!(check_down("time.apple.com", "Timed out.").starts_with("Not live."));
        let live = check_live("time.google.com", 1, "GOOG", 20_000_000, 4, 0, 0);
        assert!(live.starts_with("Live."));
        assert!(live.contains("Stratum 1"));
        assert!(live.contains("GOOG"));
    }
}
