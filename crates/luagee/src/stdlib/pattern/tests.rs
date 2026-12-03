use super::{Matcher, PatternError};
use crate::Limit;

#[test]
fn set_matching_spends_fuel_for_both_scans_even_at_a_nonzero_pattern_offset() {
    let pattern = b"xxxxxxxx[abcdefghijklmn]";
    // One step, one fuel to find the closing bracket, one fuel to scan the set.
    let mut miss = Matcher::new(b"z", pattern, 1, 3, Limit::FuelPerCall);
    assert!(matches!(miss.run(0, 8), Ok(None)));
    assert_eq!(miss.fuel, 0);

    // A successful item also pays for the step at the end of the pattern.
    let mut hit = Matcher::new(b"a", pattern, 1, 4, Limit::FuelPerCall);
    assert!(matches!(hit.run(0, 8), Ok(Some(1))));
    assert_eq!(hit.fuel, 0);

    let mut unpaid = Matcher::new(b"z", pattern, 1, 2, Limit::FuelPerCall);
    assert!(matches!(
        unpaid.run(0, 8),
        Err(PatternError::Limit(Limit::FuelPerCall))
    ));
    assert_eq!(unpaid.fuel, 0);
}

#[test]
fn a_truncated_set_reports_the_fuel_limit_and_a_paid_scan_reports_the_syntax_error() {
    let pattern = b"xxxxxxxx[abcdefghijklmnopqrstuvwxyz01234";
    let mut truncated = Matcher::new(b"a", pattern, 1, 2, Limit::FuelPerTick);
    assert!(matches!(
        truncated.run(0, 8),
        Err(PatternError::Limit(Limit::FuelPerTick))
    ));
    assert_eq!(truncated.fuel, 0);

    let mut malformed = Matcher::new(b"a", pattern, 1, 5, Limit::FuelPerTick);
    assert!(matches!(
        malformed.run(0, 8),
        Err(PatternError::Message("malformed pattern (missing ']')"))
    ));
    assert_eq!(malformed.fuel, 2);
}

#[test]
fn a_failed_greedy_branch_releases_depth_for_its_next_attempt() {
    let mut matcher = Matcher::new(b"aab", b"a*ab", 2, 16, Limit::FuelPerCall);
    assert!(matches!(matcher.run(0, 0), Ok(Some(3))));

    let mut too_shallow = Matcher::new(b"aab", b"a*ab", 1, 16, Limit::FuelPerCall);
    assert!(matches!(
        too_shallow.run(0, 0),
        Err(PatternError::Message("pattern too complex"))
    ));
}

#[test]
fn backreference_comparison_is_charged_even_when_the_bytes_differ() {
    let pattern = b"(abcdefghijklmnop)%1";
    let mut hit = Matcher::new(
        b"abcdefghijklmnopabcdefghijklmnop",
        pattern,
        4,
        22,
        Limit::FuelPerCall,
    );
    assert!(matches!(hit.run(0, 0), Ok(Some(32))));
    assert_eq!(hit.fuel, 0);

    let source = b"abcdefghijklmnopabcdefghijklmnox";
    let mut miss = Matcher::new(source, pattern, 4, 21, Limit::FuelPerCall);
    assert!(matches!(miss.run(0, 0), Ok(None)));
    assert_eq!(miss.fuel, 0);

    let mut unpaid = Matcher::new(source, pattern, 4, 20, Limit::FuelPerCall);
    assert!(matches!(
        unpaid.run(0, 0),
        Err(PatternError::Limit(Limit::FuelPerCall))
    ));
    assert_eq!(unpaid.fuel, 0);
}

#[test]
fn incomplete_captures_and_balanced_items_report_specific_errors() {
    let mut unfinished = Matcher::new(b"ab", b"(ab", 4, 16, Limit::FuelPerCall);
    assert!(matches!(unfinished.run(0, 0), Ok(Some(2))));
    assert!(matches!(
        unfinished.check_captures(),
        Err(PatternError::Message("unfinished capture"))
    ));

    let mut unbalanced = Matcher::new(b"(x)", b"%b(", 4, 16, Limit::FuelPerCall);
    assert!(matches!(
        unbalanced.run(0, 0),
        Err(PatternError::Message("unbalanced pattern"))
    ));
}

#[test]
fn prefilter_capture_overflow_and_trailing_percent_gsub_match_lua_5_1() {
    let mut lua = crate::Lua::new(
        crate::Limits::DEFAULT,
        crate::Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("lua");
    lua.exec(
        "pattern_edge_cases",
        br#"
            -- Position capture at pattern start must not be treated as literal '(' by prefilter.
            local p1, cap, p2 = string.match("hello world", "()(%w+)()")
            assert(p1 == 1 and cap == "hello" and p2 == 6)

            -- Trailing '%' in gsub replacement stands for NUL byte without out-of-bounds slice.
            local out, n = string.gsub("ab", "a", "%")
            assert(out == "\0b" and n == 1)

            -- >8 captures spill cleanly out of the inline capture buffer.
            local c1,c2,c3,c4,c5,c6,c7,c8,c9,c10 = string.match(
                "abcdefghij",
                "(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)"
            )
            assert(c1=="a" and c8=="h" and c9=="i" and c10=="j")

            -- Character set ranges spanning 64-bit word boundaries and negated classes.
            assert(string.match("123?@AZ[`az{\255", "[?-\255]+") == "?@AZ[`az{\255")
            assert(string.match("  \t\nabc", "[^%s]+") == "abc")
            assert(string.gsub("abc", "[x]", "y") == "abc")
        "#,
    )
    .expect("pattern edge cases pass");
}

#[test]
fn compiled_sets_match_the_bytewise_parser_for_every_byte() {
    use super::{CharSet, class_end, in_set};
    for pattern in [
        &b"[%a%c%d%g%l%p%s%u%w%x%z]"[..],
        b"[%A%C%D%G%L%P%S%U%W%X%Z]",
        b"[^%a%d%p%z]",
        b"[]%-%%%]]",
        b"[\x00-\xff]",
        b"[\x3e-\xc1]",
        b"[z-a%-]",
    ] {
        let end = class_end(pattern, 0).ok().expect("valid set");
        let compiled = CharSet::compile(pattern, 0, end);
        for byte in u8::MIN..=u8::MAX {
            assert_eq!(
                compiled.contains(byte),
                in_set(byte, pattern, 0, end),
                "{pattern:?}, {byte}"
            );
        }
    }
    for &class in &super::CLASS_LETTERS {
        for class in [class, class.to_ascii_uppercase()] {
            let pattern = [b'[', b'%', class, b']'];
            let compiled = CharSet::compile(&pattern, 0, pattern.len());
            for byte in u8::MIN..=u8::MAX {
                assert_eq!(
                    compiled.contains(byte),
                    super::single_class(byte, class),
                    "%{}, {byte}",
                    char::from(class)
                );
            }
        }
    }
}
