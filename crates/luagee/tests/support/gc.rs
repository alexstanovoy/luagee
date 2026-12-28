//! Shared GC-observation token list used by interpreter and AOT parity harnesses.

/// Source tokens indicating a script directly observes garbage collection behavior.
pub const GC_OBSERVATION_TOKENS: [&str; 5] =
    ["collectgarbage", "gcinfo", "newproxy", "__gc", "__mode"];

/// Returns true iff `source` contains any token indicating direct GC observation.
#[must_use]
pub fn source_observes_gc(source: &[u8]) -> bool {
    let text = String::from_utf8_lossy(source);
    GC_OBSERVATION_TOKENS
        .iter()
        .any(|token| text.contains(token))
}
