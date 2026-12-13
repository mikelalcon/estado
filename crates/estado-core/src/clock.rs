use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};

/// Current time; `ESTADO_NOW` (RFC 3339) overrides it, for tests.
pub fn now() -> ZonedDateTime {
    if let Ok(v) = std::env::var("ESTADO_NOW")
        && let Ok(ts) = v.trim().parse::<Timestamp>()
    {
        return ts.to_zoned_datetime(TimeZone::system());
    }
    ZonedDateTime::now()
}

/// `%Y-%m-%dT%H:%M:%S%:z`
pub fn stamp(z: &ZonedDateTime) -> String {
    z.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_format() {
        let z: ZonedDateTime = "2026-12-10T15:12:03+00:00[UTC]".parse().unwrap();
        assert_eq!(stamp(&z), "2026-12-10T15:12:03+00:00");
    }
}
