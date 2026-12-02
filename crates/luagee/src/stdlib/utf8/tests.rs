use super::utf8_decode;

#[test]
fn utf8_decode_consumes_exactly_one_codepoint() {
    for (input, expected) in [
        ("\0x", (0, 1)),
        ("éx", (0xE9, 2)),
        ("€x", (0x20AC, 3)),
        ("😀x", (0x1F600, 4)),
    ] {
        assert_eq!(utf8_decode(input.as_bytes()), Some(expected), "{input:?}");
    }
    assert_eq!(utf8_decode(b""), None);
}
