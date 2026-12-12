// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Building requests from untrusted values (GH-4, FJ-2, ADR 0003). Names, labels and
//! content types come from the source forge's users: in a URL each value is encoded for its
//! position, never concatenated; in a header each value is validated.

use http::HeaderValue;
use url::Url;

/// `base` with `segments` appended to its path, each encoded as one path segment: a `/`,
/// `#`, `?`, space or non-ASCII character in a value stays inside its segment.
pub fn url_with_segments<'a>(base: &Url, segments: impl IntoIterator<Item = &'a str>) -> Url {
    let mut url = base.clone();
    {
        let mut path = url
            .path_segments_mut()
            .expect("a base URL for requests has a path");
        path.pop_if_empty();
        for segment in segments {
            path.push(segment);
        }
    }
    url
}

/// `url` with a query pair appended, the value encoded as a query value: a `&`, `=` or `#`
/// in it adds no parameter and cuts nothing short.
pub fn with_query(mut url: Url, name: &str, value: &str) -> Url {
    url.query_pairs_mut().append_pair(name, value);
    url
}

/// A `Content-Type` header for an untrusted content type: the value itself when it is a
/// valid media type, `application/octet-stream` otherwise.
pub fn content_type(value: &str) -> HeaderValue {
    const FALLBACK: HeaderValue = HeaderValue::from_static("application/octet-stream");
    let Ok(media_type) = value.trim().parse::<mime::Mime>() else {
        return FALLBACK;
    };
    HeaderValue::from_str(media_type.as_ref()).unwrap_or(FALLBACK)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNTRUSTED: &str = "x&name=evil.exe#frag/../é d";

    #[test]
    fn a_path_segment_keeps_every_character_inside_it() {
        let base = Url::parse("https://forge.example/api/v1/").unwrap();
        let url = url_with_segments(&base, ["repos", UNTRUSTED, "widgets"]);
        assert_eq!(
            url.as_str(),
            "https://forge.example/api/v1/repos/x&name=evil.exe%23frag%2F..%2F%C3%A9%20d/widgets"
        );
        let segments: Vec<_> = url.path_segments().unwrap().collect();
        assert_eq!(segments.len(), 5);
        assert!(url.fragment().is_none() && url.query().is_none());
    }

    #[test]
    fn a_query_value_adds_no_parameter() {
        let base = Url::parse("https://forge.example/upload").unwrap();
        let url = with_query(base, "name", UNTRUSTED);
        let pairs: Vec<_> = url.query_pairs().collect();
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].1, UNTRUSTED);
        assert!(url.fragment().is_none());
    }

    #[test]
    fn a_valid_media_type_is_kept() {
        assert_eq!(content_type("image/png"), "image/png");
        assert_eq!(
            content_type("text/plain; charset=utf-8"),
            "text/plain; charset=utf-8"
        );
    }

    #[test]
    fn a_malformed_content_type_becomes_octet_stream() {
        for value in ["", "not a type", "text/plain\r\nX-Evil: 1", "é/è", "a/b/c"] {
            assert_eq!(content_type(value), "application/octet-stream", "{value:?}");
        }
    }
}
