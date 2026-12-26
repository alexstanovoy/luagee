use super::{Matcher, PatternError};
use crate::Limit;
use crate::work::NoWork;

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
fn compiled_sets_match_the_bytewise_parser_for_every_byte() {
    use super::{CharSet, class_end, in_set};
    let mut work = NoWork;
    for pattern in [
        &b"[%a%c%d%g%l%p%s%u%w%x%z]"[..],
        b"[%A%C%D%G%L%P%S%U%W%X%Z]",
        b"[^%a%d%p%z]",
        b"[]%-%%%]]",
        b"[\x00-\xff]",
        b"[\x3e-\xc1]",
        b"[z-a%-]",
    ] {
        let end = class_end(pattern, 0, &mut work).expect("valid set");
        let compiled = CharSet::compile(pattern, 0, end, &mut work);
        for byte in u8::MIN..=u8::MAX {
            assert_eq!(
                compiled.contains(byte),
                in_set(byte, pattern, 0, end, &mut work),
                "{pattern:?}, {byte}"
            );
        }
    }
    for &class in &super::CLASS_LETTERS {
        for class in [class, class.to_ascii_uppercase()] {
            let pattern = [b'[', b'%', class, b']'];
            let compiled = CharSet::compile(&pattern, 0, pattern.len(), &mut work);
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

#[test]
fn analyzed_pattern_matches_matcher_on_results_and_captures() {
    use super::{AnalyzedPattern, Capture, CompiledPattern, run_find, search_once};
    let cases: &[(&[u8], &[u8], bool)] = &[
        (b"aaaaaa abc123 bbb", b"%a+%d", true),
        (b"aaaaaa abc123 bbb", b"%f[%w]abc", true),
        (b"aaaaaa abc123 bbb", b"abc", true),
        (b"   hello world   ", b"^%s*(.-)%s*$", true),
        (b"k12=34", b"k(%d+)=(%d+)", true),
        (b"\"quoted\" rest", b"\"([^\"]*)\"", true),
        (b"hello world", b"()(%w+)()", true),
        (b"x(a(b)c)y", b"%b()", true),
        (b"ababab", b"(%a%a)%1%1", true),
        (b"aaabaa", b"(a*)b%1", true),
        (b"abc", b"$", true),
        (b"^abc", b"^a", false),
        (b"[]a-c-]x", b"[]a-c-]x", true),
        (b"abc", b"[^%a%A]", true),
        (b"aaab", b"a*ab", true),
        (b"aaab", b"a-b", true),
        (b"a", b"(a?)(a*)", true),
        (b"aaa", b"(a-)(a*)", true),
    ];
    for &(source, pattern, anchors) in cases {
        let parsed = AnalyzedPattern::parse(pattern, anchors)
            .unwrap_or_else(|| panic!("expected valid pattern: {}", pattern.escape_ascii()));
        let mut a_fuel = 100_000;
        let analyzed = parsed
            .search(source, 0, 200, &mut a_fuel, Limit::FuelPerCall, &mut NoWork)
            .expect("analyzed search");

        let mut m = Matcher::new(source, pattern, 200, 100_000, Limit::FuelPerCall);
        let anchored = anchors && pattern.first() == Some(&b'^');
        let expected = run_find(&mut m, 0, anchored, true).expect("matcher search");

        match (analyzed, expected) {
            (None, None) => {}
            (Some((as_, ae, acaps)), Some((ms, me))) => {
                assert_eq!((as_, ae), (ms, me), "span for {}", pattern.escape_ascii());
                assert_eq!(acaps.len(), m.captures().len());
                for i in 0..acaps.len() {
                    let ac = acaps.get(i);
                    let mc = m.captures().get(i);
                    let same = match (ac, mc) {
                        (Some(Capture::Span(a, b)), Some(Capture::Span(c, d))) => (a, b) == (c, d),
                        (Some(Capture::Position(a)), Some(Capture::Position(b))) => a == b,
                        _ => false,
                    };
                    assert!(
                        same,
                        "capture {i} for {}: {ac:?} != {mc:?}",
                        pattern.escape_ascii()
                    );
                }
            }
            (a, b) => panic!(
                "mismatch for {}: analyzed={:?} matcher={:?}",
                pattern.escape_ascii(),
                a.map(|(s, e, _)| (s, e)),
                b
            ),
        }

        // Verify search_once matches AnalyzedPattern::search with identical fuel consumption.
        let mut once_fuel = 100_000;
        let once = search_once(
            source,
            pattern,
            0,
            anchors,
            true,
            200,
            &mut once_fuel,
            Limit::FuelPerCall,
            &mut NoWork,
        )
        .expect("search_once");
        assert_eq!(once.is_some(), expected.is_some());
        assert_eq!(once_fuel + parsed.parse_fuel, a_fuel);

        let mut c_fuel = 100_000;
        let compiled = CompiledPattern::parse_metered(
            pattern,
            anchors,
            &mut c_fuel,
            Limit::FuelPerCall,
            &mut NoWork,
        )
        .expect("compiled pattern");
        assert!(compiled.into_analyzed().is_some());
    }
}

#[test]
fn analyzed_pattern_enforces_exact_steps_and_recursion_depth() {
    use super::{AnalyzedPattern, search_once};

    // Depth release on greedy backtrack: a*ab needs depth 2 (fails at 1, succeeds at 2).
    let greedy = AnalyzedPattern::parse(b"a*ab", true).expect("valid");
    let mut fuel = 100;
    assert!(matches!(
        greedy.search(b"aab", 0, 1, &mut fuel, Limit::FuelPerCall, &mut NoWork),
        Err(PatternError::Message("pattern too complex"))
    ));
    let mut fuel = 100;
    let found = greedy
        .search(b"aab", 0, 2, &mut fuel, Limit::FuelPerCall, &mut NoWork)
        .expect("depth 2 succeeds");
    assert_eq!(found.map(|(s, e, _)| (s, e)), Some((0, 3)));
    let exact_steps = 100 - fuel;
    let mut exact = exact_steps;
    assert!(
        greedy
            .search(b"aab", 0, 2, &mut exact, Limit::FuelPerCall, &mut NoWork)
            .expect("exact fuel succeeds")
            .is_some()
    );
    assert_eq!(exact, 0);
    let mut short = exact_steps - 1;
    assert!(matches!(
        greedy.search(b"aab", 0, 2, &mut short, Limit::FuelPerCall, &mut NoWork),
        Err(PatternError::Limit(Limit::FuelPerCall))
    ));

    // Zero pattern_depth rejects even trivial matches.
    let simple = AnalyzedPattern::parse(b"a", true).expect("valid");
    let mut fuel = 100;
    assert!(matches!(
        simple.search(b"a", 0, 0, &mut fuel, Limit::FuelPerCall, &mut NoWork),
        Err(PatternError::Message("pattern too complex"))
    ));

    // Inline optional backtracking chain hits a bounded pattern_depth inside AnalyzedPattern.
    let mut inline_opt = b"a?".repeat(12);
    inline_opt.push(b'b');
    let inline_src = vec![b'a'; 12];
    let parsed_inline = AnalyzedPattern::parse(&inline_opt, true).expect("inline optional chain");
    let mut fuel = 100_000;
    assert!(matches!(
        parsed_inline.search(
            &inline_src,
            0,
            8,
            &mut fuel,
            Limit::FuelPerCall,
            &mut NoWork
        ),
        Err(PatternError::Message("pattern too complex"))
    ));

    // Oversized patterns return None from AnalyzedPattern::parse and fall back to Matcher via search_once.
    let mut opt_pat = b"a?".repeat(250);
    opt_pat.push(b'b');
    let opt_src = vec![b'a'; 250];
    assert!(AnalyzedPattern::parse(&opt_pat, true).is_none());
    let mut fuel = 100_000;
    assert!(matches!(
        search_once(
            &opt_src,
            &opt_pat,
            0,
            true,
            true,
            200,
            &mut fuel,
            Limit::FuelPerCall,
            &mut NoWork
        ),
        Err(PatternError::Message("pattern too complex"))
    ));

    // Inline 31-class pattern meters straight-line ops (32 ops = 8 steps per full attempt) and short sets carry
    // remainder fuel across the whole pattern without dropping bytes.
    let mut pat31 = b"%a".repeat(31);
    pat31.push(b'1');
    let parsed31 = AnalyzedPattern::parse(&pat31, true).expect("31-class pattern fits inline");
    assert_eq!(parsed31.parse_fuel, 63 / 16);
    let src31 = vec![b'a'; 31];
    let mut fuel = 1_000;
    assert!(
        parsed31
            .search(&src31, 0, 200, &mut fuel, Limit::FuelPerCall, &mut NoWork)
            .expect("search")
            .is_none()
    );
    // Position 0 executes all 32 ops (8 fuel), and positions 1..=30 execute 31..=2 ops (`next_start` skips at == 31).
    let spent = 1_000 - fuel;
    let expected_steps: u64 = (2..=32usize).map(|ops| ops.div_ceil(4) as u64).sum();
    assert_eq!(spent, expected_steps);

    // 16 short `[ab]` sets fit inline and carry remainders across all 16 sets (16 * 8 = 128 bytes -> 8 fuel).
    let sets16 = b"[ab]".repeat(16);
    let parsed_sets = AnalyzedPattern::parse(&sets16, true).expect("16 sets fit inline");
    assert_eq!(parsed_sets.parse_fuel, 8);
    // 17 distinct byte sets exceed inline set capacity and fall back cleanly.
    let mut distinct17 = Vec::new();
    for i in 0..17u8 {
        distinct17.extend_from_slice(&[b'[', b'a' + i, b'z', b']']);
    }
    assert!(AnalyzedPattern::parse(&distinct17, true).is_none());
    // 33 repeated `[ab]` sets exceed inline op capacity and fall back cleanly.
    let sets33 = b"[ab]".repeat(33);
    assert!(AnalyzedPattern::parse(&sets33, true).is_none());

    // Malformed patterns return None from parse and preserve lazy errors through search_once.
    for malformed in [
        &b"("[..],
        b")",
        b"%",
        b"[a",
        b"[a-%]",
        b"%f",
        b"%1",
        b"(%1)",
        b"%bx",
    ] {
        assert!(
            AnalyzedPattern::parse(malformed, true).is_none(),
            "expected malformed: {}",
            malformed.escape_ascii()
        );
    }
    let mut fuel = 100;
    assert!(
        search_once(
            b"x",
            b"a[",
            0,
            true,
            true,
            200,
            &mut fuel,
            Limit::FuelPerCall,
            &mut NoWork
        )
        .expect("lazy miss does not error")
        .is_none()
    );
    let mut fuel = 100;
    assert!(matches!(
        search_once(
            b"a",
            b"a[",
            0,
            true,
            true,
            200,
            &mut fuel,
            Limit::FuelPerCall,
            &mut NoWork
        ),
        Err(PatternError::Message("malformed pattern (missing ']')"))
    ));
}
