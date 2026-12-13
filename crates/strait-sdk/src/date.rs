// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The server's time, as a response's `Date` header gives it. A cursor's window starts at
//! the server's time, never the local clock, which may be off (GH-41, ADR 0008).

use http::HeaderMap;
use jiff::Timestamp;
use jiff::fmt::rfc2822::{DateTimeParser, DateTimePrinter};

/// The time a response's `Date` header gives, to the second; none when it has no header or
/// one that isn't an HTTP date.
pub fn server_date(headers: &HeaderMap) -> Option<Timestamp> {
    let value = headers.get(http::header::DATE)?.to_str().ok()?;
    let at = DateTimeParser::new().parse_timestamp(value).ok()?;
    Timestamp::from_second(at.as_second()).ok()
}

/// A time as an HTTP date (RFC 9110), as a server writes it in a `Date` header.
pub fn http_date(at: Timestamp) -> String {
    let second = Timestamp::from_second(at.as_second()).unwrap_or(at);
    DateTimePrinter::new()
        .timestamp_to_rfc9110_string(&second)
        .expect("a timestamp always prints as an HTTP date")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(date: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(http::header::DATE, date.parse().unwrap());
        headers
    }

    #[test]
    fn a_date_header_is_the_servers_time_to_the_second() {
        assert_eq!(
            server_date(&headers("Wed, 02 Dec 2026 13:00:07 GMT")),
            Some("2026-12-02T13:00:07Z".parse().unwrap())
        );
        assert_eq!(server_date(&headers("yesterday")), None);
        assert_eq!(server_date(&HeaderMap::new()), None);
    }

    #[test]
    fn an_http_date_reads_back_as_the_same_second() {
        let at: Timestamp = "2026-12-02T13:00:07.250Z".parse().unwrap();
        assert_eq!(http_date(at), "Wed, 02 Dec 2026 13:00:07 GMT");
        assert_eq!(
            server_date(&headers(&http_date(at))),
            Some("2026-12-02T13:00:07Z".parse().unwrap())
        );
    }
}
