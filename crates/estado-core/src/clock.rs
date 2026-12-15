//! UTC epoch-millisecond clock with `ESTADO_NOW` override for deterministic tests.

use jiff::Timestamp;

/// Current UTC epoch milliseconds. Honors `ESTADO_NOW` (RFC 3339 or integer ms) for tests.
pub fn now_ms() -> i64 {
    if let Ok(v) = std::env::var("ESTADO_NOW") {
        let trimmed = v.trim();
        if let Ok(ms) = trimmed.parse::<i64>() {
            return ms;
        }
        if let Ok(ts) = trimmed.parse::<Timestamp>() {
            return ts.as_millisecond();
        }
    }
    Timestamp::now().as_millisecond()
}

/// Format UTC epoch milliseconds as RFC 3339 (`YYYY-MM-DDTHH:MM:SS.sssZ`) for display/API.
pub fn format_ms(ms: i64) -> String {
    Timestamp::from_millisecond(ms)
        .map(|ts| ts.to_string())
        .unwrap_or_else(|_| ms.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_ms_renders_rfc3339() {
        let ts: Timestamp = "2026-12-15T15:30:00.123Z".parse().unwrap();
        assert_eq!(format_ms(ts.as_millisecond()), "2026-12-15T15:30:00.123Z");
    }
}
