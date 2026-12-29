// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Building requests from untrusted values (GH-4, FJ-2, ADR 0003). Names, labels and
//! content types come from the source forge's users: in a URL each value is encoded for its
//! position, never concatenated; in a header each value is validated.

use http::HeaderValue;
use percent_encoding::{percent_decode_str, percent_encode_byte};
use url::{Position, Url};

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

/// The segments of a URL's path, each decoded: what [`url_with_segments`] put there. A `/`
/// that ends the path opens no segment.
pub fn path_segments(url: &Url) -> Vec<String> {
    let mut segments: Vec<String> = url
        .path_segments()
        .into_iter()
        .flatten()
        .map(|segment| percent_decode_str(segment).decode_utf8_lossy().into_owned())
        .collect();
    segments.pop_if(|last| last.is_empty());
    segments
}

/// `url` with a query pair appended, the value encoded as a query value: a `&`, `=` or `#`
/// in it adds no parameter and cuts nothing short.
pub fn with_query(mut url: Url, name: &str, value: &str) -> Url {
    url.query_pairs_mut().append_pair(name, value);
    url
}

/// `url` as RFC 3986 writes it, which is what the schema's `uri` is and any language reads. The
/// `url` crate keeps characters that a browser takes and the RFC has none of, such as the
/// brackets of `/pages/[slug].tsx`: each is percent-encoded, and the URL's meaning is the same.
pub fn uri(url: &Url) -> String {
    let text = url.as_str();
    // Up to here, brackets are an IPv6 address's.
    let path = url[..Position::BeforePath].len();
    let fragment = url
        .fragment()
        .map_or(text.len(), |fragment| text.len() - fragment.len());
    let bytes = text.as_bytes();
    let escaped = |at: usize| {
        let two = bytes.get(at + 1..at + 3);
        two.is_some_and(|two| two.iter().all(u8::is_ascii_hexdigit))
    };
    let mut uri = String::with_capacity(text.len());
    for (at, character) in text.char_indices() {
        let kept = match character {
            '%' => escaped(at),
            '[' | ']' => at < path,
            '#' => at < fragment,
            character if character.is_ascii_alphanumeric() => true,
            character => "-._~:/?@!$&'()*+,;=".contains(character),
        };
        if kept {
            uri.push(character);
        } else {
            let mut encoded = [0; 4];
            for byte in character.encode_utf8(&mut encoded).bytes() {
                uri.push_str(percent_encode_byte(byte));
            }
        }
    }
    uri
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
    fn a_uri_has_only_what_rfc_3986_allows() {
        for (written, uri) in [
            // What the `url` crate leaves as it is, in each part.
            (
                "https://forge.example/pages/[slug]^a|b.tsx?labels[]=a|{b}`^#L1[2]#3",
                "https://forge.example/pages/%5Bslug%5D%5Ea%7Cb.tsx?labels%5B%5D=a%7C%7Bb%7D%60%5E#L1%5B2%5D%233",
            ),
            (
                "https://forge.example/100%/%zz/%5b",
                "https://forge.example/100%25/%25zz/%5b",
            ),
            (
                "mailto:a b[c]@forge.example",
                "mailto:a%20b%5Bc%5D@forge.example",
            ),
            // A host's brackets are an IPv6 address's.
            ("http://[::1]:3000/[a]", "http://[::1]:3000/%5Ba%5D"),
            // And nothing else changes.
            (
                "https://ada@forge.example:8443/a;b=c/~d'(e)!?q=1&r=%20+$,*:@/?#f/?",
                "https://ada@forge.example:8443/a;b=c/~d'(e)!?q=1&r=%20+$,*:@/?#f/?",
            ),
        ] {
            let url = Url::parse(written).unwrap();
            assert_eq!(super::uri(&url), uri);
            // The same page, for anything that reads it back.
            assert_eq!(super::uri(&Url::parse(uri).unwrap()), uri);
        }
    }

    #[test]
    fn a_path_reads_back_as_the_segments_it_was_made_of() {
        let base = Url::parse("https://forge.example/").unwrap();
        for segments in [vec!["acme", UNTRUSTED], vec!["100%25", "a+b"]] {
            let url = url_with_segments(&base, segments.iter().copied());
            assert_eq!(path_segments(&url), segments);
        }
        // A `/` at the end opens no segment.
        let url = Url::parse("https://forge.example/acme/widgets/").unwrap();
        assert_eq!(path_segments(&url), ["acme", "widgets"]);
        assert!(path_segments(&base).is_empty());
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
