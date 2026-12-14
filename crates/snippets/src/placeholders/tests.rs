use super::*;
use chrono::{NaiveDate, TimeZone};
use std::collections::HashMap;

#[allow(clippy::too_many_arguments)]
fn dt(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32, nanos: u32, offset_secs: i32) -> DateTime<FixedOffset> {
    let naive = NaiveDate::from_ymd_opt(y, mo, d).unwrap().and_hms_nano_opt(h, mi, s, nanos).unwrap();
    FixedOffset::east_opt(offset_secs).unwrap().from_local_datetime(&naive).single().unwrap()
}

/// Wednesday 1 June 2022, 18:45:30.123 at UTC+1.
fn now() -> DateTime<FixedOffset> {
    dt(2022, 6, 1, 18, 45, 30, 123_000_000, 3600)
}

fn ctx() -> Context {
    Context::at(now())
}

fn r(src: &str, ctx: &Context) -> String {
    Template::parse(src).render(ctx).text
}

fn fmt(t: DateTime<FixedOffset>, pattern: &str) -> String {
    format_date(&t, pattern)
}

// ----------------------------------------------------------------------------------- basics

#[test]
fn plain_text_is_unchanged() {
    let t = Template::parse("Hello, world! 👋\nLine two");
    assert!(!t.has_placeholders());
    assert_eq!(t.render(&ctx()), Rendered { text: "Hello, world! 👋\nLine two".into(), cursor: None });
    assert!(t.arguments().is_empty());
    assert_eq!(t.requirements(), Requirements::default());
}

#[test]
fn empty_template() {
    let t = Template::parse("");
    assert!(!t.has_placeholders());
    assert_eq!(t.render(&ctx()).text, "");
}

#[test]
fn has_placeholders_only_for_recognised_ones() {
    assert!(Template::parse("x {date} y").has_placeholders());
    assert!(Template::parse("{cursor}").has_placeholders());
    assert!(!Template::parse("{foo}").has_placeholders());
    assert!(!Template::parse("\\{date}").has_placeholders());
}

#[test]
fn parsing_is_deterministic() {
    let src = "a {argument} {date format=\"y\"} {clipboard | trim}";
    assert_eq!(Template::parse(src), Template::parse(src));
}

// ------------------------------------------------------------------------- clipboard/selection

#[test]
fn clipboard_latest_and_offsets() {
    let c = ctx().with_clipboard(["latest", "second", "third"]);
    assert_eq!(r("{clipboard}", &c), "latest");
    assert_eq!(r("{clipboard offset=0}", &c), "latest");
    assert_eq!(r("{clipboard offset=1}", &c), "second");
    assert_eq!(r("{clipboard offset=\"2\"}", &c), "third");
    assert_eq!(r("{clipboard offset=+1}", &c), "second");
    assert_eq!(r("{clipboard offset=3}", &c), "");
}

#[test]
fn clipboard_empty_history_renders_empty() {
    assert_eq!(r("[{clipboard}]", &ctx()), "[]");
}

#[test]
fn clipboard_invalid_offset_stays_literal() {
    let c = ctx().with_clipboard(["x"]);
    assert_eq!(r("{clipboard offset=-1}", &c), "{clipboard offset=-1}");
    assert_eq!(r("{clipboard offset=two}", &c), "{clipboard offset=two}");
}

#[test]
fn selection() {
    assert_eq!(r("<{selection}>", &ctx().with_selection("picked")), "<picked>");
    assert_eq!(r("<{selection}>", &ctx()), "<>");
}

// ----------------------------------------------------------------------------------- cursor

#[test]
fn cursor_position_in_chars() {
    let out = Template::parse("Hello {cursor}world").render(&ctx());
    assert_eq!(out, Rendered { text: "Hello world".into(), cursor: Some(6) });
}

#[test]
fn first_cursor_wins() {
    let out = Template::parse("a{cursor}b{cursor}c").render(&ctx());
    assert_eq!(out.text, "abc");
    assert_eq!(out.cursor, Some(1));
}

#[test]
fn cursor_counts_unicode_scalars_and_rendered_values() {
    let out = Template::parse("héllo👋{cursor}!").render(&ctx());
    assert_eq!(out.cursor, Some(6));
    let out = Template::parse("{clipboard}{cursor}").render(&ctx().with_clipboard(["abc"]));
    assert_eq!(out.cursor, Some(3));
    let out = Template::parse("{cursor}start").render(&ctx());
    assert_eq!(out.cursor, Some(0));
}

#[test]
fn cursor_ignores_modifiers_and_absent_cursor_is_none() {
    assert_eq!(Template::parse("ab{cursor | uppercase}").render(&ctx()).cursor, Some(2));
    assert_eq!(Template::parse("abc").render(&ctx()).cursor, None);
}

// ------------------------------------------------------------------------------ date defaults

#[test]
fn date_defaults_match_raycast() {
    let c = ctx();
    assert_eq!(r("{date}", &c), "1 Jun 2022");
    assert_eq!(r("{time}", &c), "6:45 pm");
    assert_eq!(r("{datetime}", &c), "1 Jun 2022 at 6:45 pm");
    assert_eq!(r("{day}", &c), "Wednesday");
}

#[test]
fn time_default_midnight_and_noon() {
    assert_eq!(r("{time}", &Context::at(dt(2022, 6, 1, 0, 5, 0, 0, 0))), "12:05 am");
    assert_eq!(r("{time}", &Context::at(dt(2022, 6, 1, 12, 0, 0, 0, 0))), "12:00 pm");
    assert_eq!(r("{time}", &Context::at(dt(2022, 6, 1, 9, 7, 0, 0, 0))), "9:07 am");
}

#[test]
fn locale_variants() {
    let c = ctx();
    assert_eq!(r("{date locale=\"en-US\"}", &c), "Jun 1, 2022");
    assert_eq!(r("{time locale=\"en-US\"}", &c), "6:45 PM");
    assert_eq!(r("{datetime locale=\"en-US\"}", &c), "Jun 1, 2022 at 6:45 PM");
    assert_eq!(r("{time locale=\"en-US-u-hc-h23\"}", &c), "18:45");
    assert_eq!(r("{time locale=\"en-GB-u-hc-h23\"}", &c), "18:45");
    assert_eq!(r("{day locale=\"en-US\"}", &c), "Wednesday");
    // Non-English locales are accepted and fall back to the defaults.
    assert_eq!(r("{date locale=\"fr-FR\"}", &c), "1 Jun 2022");
    assert_eq!(r("{date locale=\"fr-FR\" offset=\"+1d\"}", &c), "2 Jun 2022");
    // format wins over locale.
    assert_eq!(r("{time format=\"HH:mm\" locale=\"en-US\"}", &c), "18:45");
}

// ------------------------------------------------------------------------------------ offsets

#[test]
fn offsets_from_raycast_docs() {
    let c = ctx();
    assert_eq!(r("{date offset=\"+2y +5M\"}", &c), "1 Nov 2024");
    assert_eq!(r("{time offset=\"+3h +30m\"}", &c), "10:15 pm");
    assert_eq!(r("{day offset=-3d}", &c), "Sunday");
    assert_eq!(r("{datetime offset=+1h}", &c), "1 Jun 2022 at 7:45 pm");
    assert_eq!(r("{date format=\"yyyy-MM-dd\" offset=\"+3M -5d\"}", &c), "2022-08-27");
}

#[test]
fn offsets_cross_day_and_year_boundaries() {
    let c = ctx();
    assert_eq!(r("{datetime offset=\"+6h\"}", &c), "2 Jun 2022 at 12:45 am");
    assert_eq!(r("{date offset=\"-6M\"}", &c), "1 Dec 2021");
    assert_eq!(r("{date offset=\"-1y\"}", &c), "1 Jun 2021");
    assert_eq!(r("{time offset=\"-19h\"}", &c), "11:45 pm");
    assert_eq!(r("{date offset=\"-19h\"}", &c), "31 May 2022");
    assert_eq!(r("{time offset=\"+90m\"}", &c), "8:15 pm");
}

#[test]
fn month_arithmetic_clamps_to_month_end() {
    let jan31_2023 = Context::at(dt(2023, 1, 31, 10, 0, 0, 0, 0));
    assert_eq!(r("{date offset=+1M}", &jan31_2023), "28 Feb 2023");
    let jan31_2024 = Context::at(dt(2024, 1, 31, 10, 0, 0, 0, 0));
    assert_eq!(r("{date offset=+1M}", &jan31_2024), "29 Feb 2024");
    assert_eq!(r("{date offset=+3M}", &jan31_2024), "30 Apr 2024");
    let mar31_2024 = Context::at(dt(2024, 3, 31, 10, 0, 0, 0, 0));
    assert_eq!(r("{date offset=-1M}", &mar31_2024), "29 Feb 2024");
    let feb29_2024 = Context::at(dt(2024, 2, 29, 10, 0, 0, 0, 0));
    assert_eq!(r("{date offset=+1y}", &feb29_2024), "28 Feb 2025");
    assert_eq!(r("{date offset=+4y}", &feb29_2024), "29 Feb 2028");
    let dec31_2023 = Context::at(dt(2023, 12, 31, 10, 0, 0, 0, 0));
    assert_eq!(r("{date offset=+2M}", &dec31_2023), "29 Feb 2024");
    let may31 = Context::at(dt(2023, 5, 31, 10, 0, 0, 0, 0));
    assert_eq!(r("{date offset=+1M}", &may31), "30 Jun 2023");
}

#[test]
fn larger_units_apply_first() {
    let jan31 = Context::at(dt(2024, 1, 31, 10, 0, 0, 0, 0));
    assert_eq!(r("{date offset=\"+1M +1d\"}", &jan31), "1 Mar 2024");
    assert_eq!(r("{date offset=\"+1d +1M\"}", &jan31), "1 Mar 2024");
}

#[test]
fn offset_tokens_sum_and_cancel() {
    let c = ctx();
    assert_eq!(r("{date offset=\"+1y -12M\"}", &c), "1 Jun 2022");
    assert_eq!(r("{date offset=\"+1d+1d\"}", &c), "3 Jun 2022");
    assert_eq!(r("{date offset=\"3d\"}", &c), "4 Jun 2022");
    assert_eq!(r("{date offset=\"\"}", &c), "1 Jun 2022");
    assert_eq!(r("{time offset=\"+60m -1h\"}", &c), "6:45 pm");
}

#[test]
fn invalid_offsets_stay_literal() {
    let c = ctx();
    for src in [
        "{date offset=\"+ 2d\"}",
        "{date offset=\"+2w\"}",
        "{date offset=\"+2\"}",
        "{date offset=\"2D\"}",
        "{date offset=abc}",
        "{date offset=\"+9999999999y\"}",
        "{date offset=\"+1H\"}",
    ] {
        assert_eq!(r(src, &c), src, "{src}");
    }
}

#[test]
fn out_of_range_offset_falls_back_to_now() {
    assert_eq!(r("{date offset=\"+999999999y\"}", &ctx()), "1 Jun 2022");
}

#[test]
fn units_are_case_sensitive() {
    let c = ctx();
    assert_eq!(r("{datetime offset=\"+1m\"}", &c), "1 Jun 2022 at 6:46 pm");
    assert_eq!(r("{datetime offset=\"+1M\"}", &c), "1 Jul 2022 at 6:45 pm");
}

// ------------------------------------------------------------------------------------ formats

#[test]
fn raycast_manual_format_examples() {
    let t = dt(2022, 6, 15, 13, 44, 39, 945_000_000, 0);
    let c = Context::at(t);
    let cases = [
        ("EEEE, MMM d, yyyy", "Wednesday, Jun 15, 2022"),
        ("MM/dd/yyyy", "06/15/2022"),
        ("MM-dd-yyyy HH:mm", "06-15-2022 13:44"),
        ("MMM d, h:mm a", "Jun 15, 1:44 PM"),
        ("MMMM yyyy", "June 2022"),
        ("MMM d, yyyy", "Jun 15, 2022"),
        ("E, d MMM yyyy HH:mm:ss Z", "Wed, 15 Jun 2022 13:44:39 +0000"),
        ("yyyy-MM-dd'T'HH:mm:ssZ", "2022-06-15T13:44:39+0000"),
        ("dd.MM.yy", "15.06.22"),
        ("HH:mm:ss.SSS", "13:44:39.945"),
        ("h:mm 'on the eve of' MMMM d", "1:44 on the eve of June 15"),
    ];
    for (pattern, expected) in cases {
        assert_eq!(fmt(t, pattern), expected, "{pattern}");
        assert_eq!(r(&format!("{{date format=\"{pattern}\"}}"), &c), expected, "{pattern}");
    }
}

#[test]
fn format_on_time_and_day_placeholders() {
    let c = ctx();
    assert_eq!(r("{time format=\"HH:mm:ss\"}", &c), "18:45:30");
    assert_eq!(r("{day format=\"EEE\"}", &c), "Wed");
    assert_eq!(r("{datetime format=\"yyyy-MM-dd'T'HH:mm\"}", &c), "2022-06-01T18:45");
    assert_eq!(r("{date format=yyyy}", &c), "2022");
}

#[test]
fn year_fields() {
    let t = dt(2022, 1, 5, 8, 3, 7, 7_000, 19_800);
    assert_eq!(fmt(t, "y"), "2022");
    assert_eq!(fmt(t, "yy"), "22");
    assert_eq!(fmt(t, "yyy"), "2022");
    assert_eq!(fmt(t, "yyyy"), "2022");
    assert_eq!(fmt(t, "yyyyy"), "02022");
    assert_eq!(fmt(t, "u"), "2022");
    assert_eq!(fmt(dt(2005, 1, 5, 0, 0, 0, 0, 0), "yy"), "05");
    // ISO week-based year: 1 Jan 2022 (Saturday) is in week 52 of 2021.
    assert_eq!(fmt(dt(2022, 1, 1, 0, 0, 0, 0, 0), "Y-w"), "2021-52");
    assert_eq!(fmt(dt(2022, 1, 1, 0, 0, 0, 0, 0), "YYYY"), "2021");
}

#[test]
fn month_fields() {
    let t = dt(2022, 1, 5, 8, 3, 7, 7_000, 19_800);
    assert_eq!(fmt(t, "M"), "1");
    assert_eq!(fmt(t, "MM"), "01");
    assert_eq!(fmt(t, "MMM"), "Jan");
    assert_eq!(fmt(t, "MMMM"), "January");
    assert_eq!(fmt(t, "MMMMM"), "J");
    assert_eq!(fmt(t, "LLL"), "Jan");
    assert_eq!(fmt(dt(2022, 9, 1, 0, 0, 0, 0, 0), "MMM MMMM"), "Sep September");
    assert_eq!(fmt(dt(2022, 12, 1, 0, 0, 0, 0, 0), "M MM"), "12 12");
}

#[test]
fn day_and_week_fields() {
    let t = dt(2022, 1, 5, 8, 3, 7, 7_000, 19_800); // Wednesday
    assert_eq!(fmt(t, "d"), "5");
    assert_eq!(fmt(t, "dd"), "05");
    assert_eq!(fmt(t, "D"), "5");
    assert_eq!(fmt(t, "DDD"), "005");
    assert_eq!(fmt(dt(2022, 12, 31, 0, 0, 0, 0, 0), "D"), "365");
    assert_eq!(fmt(t, "F"), "1");
    assert_eq!(fmt(dt(2022, 1, 15, 0, 0, 0, 0, 0), "F"), "3");
    assert_eq!(fmt(t, "w"), "1");
    assert_eq!(fmt(t, "ww"), "01");
    assert_eq!(fmt(t, "E"), "Wed");
    assert_eq!(fmt(t, "EE"), "Wed");
    assert_eq!(fmt(t, "EEE"), "Wed");
    assert_eq!(fmt(t, "EEEE"), "Wednesday");
    assert_eq!(fmt(t, "EEEEE"), "W");
    assert_eq!(fmt(t, "EEEEEE"), "We");
    assert_eq!(fmt(t, "e"), "4");
    assert_eq!(fmt(t, "ee"), "04");
    assert_eq!(fmt(t, "eee"), "Wed");
    assert_eq!(fmt(t, "eeee"), "Wednesday");
    assert_eq!(fmt(t, "c"), "4");
    assert_eq!(fmt(t, "cccc"), "Wednesday");
    assert_eq!(fmt(dt(2022, 1, 2, 0, 0, 0, 0, 0), "e EEEE"), "1 Sunday");
    assert_eq!(fmt(dt(2022, 1, 8, 0, 0, 0, 0, 0), "e EEEE"), "7 Saturday");
}

#[test]
fn quarter_and_era_fields() {
    let t = dt(2022, 1, 5, 8, 3, 7, 7_000, 19_800);
    assert_eq!(fmt(t, "Q"), "1");
    assert_eq!(fmt(t, "QQ"), "01");
    assert_eq!(fmt(t, "QQQ"), "Q1");
    assert_eq!(fmt(t, "QQQQ"), "1st quarter");
    assert_eq!(fmt(dt(2022, 11, 5, 0, 0, 0, 0, 0), "QQQQ q"), "4th quarter 4");
    assert_eq!(fmt(t, "G"), "AD");
    assert_eq!(fmt(t, "GGG"), "AD");
    assert_eq!(fmt(t, "GGGG"), "Anno Domini");
    assert_eq!(fmt(t, "GGGGG"), "A");
}

#[test]
fn hour_fields() {
    let morning = dt(2022, 1, 5, 8, 3, 7, 0, 0);
    assert_eq!(fmt(morning, "h hh H HH K KK k kk"), "8 08 8 08 8 08 8 08");
    let midnight = dt(2022, 1, 5, 0, 15, 0, 0, 0);
    assert_eq!(fmt(midnight, "h H K k a"), "12 0 0 24 AM");
    let noon = dt(2022, 1, 5, 12, 15, 0, 0, 0);
    assert_eq!(fmt(noon, "h H K k a"), "12 12 0 12 PM");
    let late = dt(2022, 1, 5, 23, 0, 0, 0, 0);
    assert_eq!(fmt(late, "h HH K k"), "11 23 11 23");
}

#[test]
fn minute_second_fraction_fields() {
    let t = dt(2022, 1, 5, 8, 3, 7, 7_000, 0);
    assert_eq!(fmt(t, "m mm s ss"), "3 03 7 07");
    assert_eq!(fmt(t, "S"), "0");
    assert_eq!(fmt(t, "SSS"), "000");
    assert_eq!(fmt(t, "SSSSSS"), "000007");
    assert_eq!(fmt(t, "SSSSSSSSSSS"), "00000700000");
    assert_eq!(fmt(dt(2022, 1, 5, 0, 0, 0, 945_000_000, 0), "S SS SSS"), "9 94 945");
    assert_eq!(fmt(t, "A"), "28987000");
}

#[test]
fn period_field() {
    assert_eq!(fmt(dt(2022, 1, 5, 8, 0, 0, 0, 0), "a aaaa aaaaa"), "AM AM a");
    assert_eq!(fmt(dt(2022, 1, 5, 20, 0, 0, 0, 0), "a aaaaa"), "PM p");
}

#[test]
fn zone_fields_positive_offset() {
    let t = dt(2022, 1, 5, 8, 3, 7, 0, 19_800); // +05:30
    assert_eq!(fmt(t, "Z"), "+0530");
    assert_eq!(fmt(t, "ZZZ"), "+0530");
    assert_eq!(fmt(t, "ZZZZ"), "GMT+05:30");
    assert_eq!(fmt(t, "ZZZZZ"), "+05:30");
    assert_eq!(fmt(t, "X"), "+0530");
    assert_eq!(fmt(t, "XX"), "+0530");
    assert_eq!(fmt(t, "XXX"), "+05:30");
    assert_eq!(fmt(t, "XXXX"), "+0530");
    assert_eq!(fmt(t, "XXXXX"), "+05:30");
    assert_eq!(fmt(t, "x"), "+0530");
    assert_eq!(fmt(t, "xxx"), "+05:30");
    assert_eq!(fmt(t, "O"), "GMT+5:30");
    assert_eq!(fmt(t, "OOOO"), "GMT+05:30");
    assert_eq!(fmt(t, "z"), "GMT+5:30");
    assert_eq!(fmt(t, "zzzz"), "GMT+05:30");
    let whole = dt(2022, 1, 5, 8, 3, 7, 0, 3600);
    assert_eq!(fmt(whole, "X O"), "+01 GMT+1");
}

#[test]
fn zone_fields_negative_and_utc() {
    let neg = dt(2022, 1, 5, 8, 3, 7, 0, -12_600); // -03:30
    assert_eq!(fmt(neg, "Z"), "-0330");
    assert_eq!(fmt(neg, "X"), "-0330");
    assert_eq!(fmt(neg, "XXX"), "-03:30");
    assert_eq!(fmt(neg, "ZZZZ"), "GMT-03:30");
    assert_eq!(fmt(dt(2022, 1, 5, 8, 3, 7, 0, -18_000), "X"), "-05");
    let utc = dt(2022, 1, 5, 8, 3, 7, 0, 0);
    assert_eq!(fmt(utc, "Z"), "+0000");
    assert_eq!(fmt(utc, "ZZZZ"), "GMT");
    assert_eq!(fmt(utc, "ZZZZZ"), "Z");
    assert_eq!(fmt(utc, "X"), "Z");
    assert_eq!(fmt(utc, "XXX"), "Z");
    assert_eq!(fmt(utc, "x"), "+00");
    assert_eq!(fmt(utc, "xxx"), "+00:00");
    assert_eq!(fmt(utc, "O"), "GMT");
}

#[test]
fn quoting_and_literals() {
    let t = dt(2022, 1, 5, 8, 3, 7, 0, 0);
    assert_eq!(fmt(t, "'o''clock'"), "o'clock");
    assert_eq!(fmt(t, "h''mm"), "8'03");
    assert_eq!(fmt(t, "''"), "'");
    assert_eq!(fmt(t, "h 'h'"), "8 h");
    assert_eq!(fmt(t, "'yyyy' yyyy"), "yyyy 2022");
    assert_eq!(fmt(t, "'unterminated yyyy"), "unterminated yyyy");
    assert_eq!(fmt(t, "yyyy/MM/dd - [HH]"), "2022/01/05 - [08]");
    assert_eq!(fmt(t, "dd日"), "05日");
    // Unsupported letters are copied through.
    assert_eq!(fmt(t, "J bbb"), "J bbb");
    assert_eq!(fmt(t, ""), "");
}

// --------------------------------------------------------------------------------------- uuid

#[test]
fn uuid_is_uppercase_v4_and_unique() {
    let a = r("{uuid}", &ctx());
    let b = r("{uuid}", &ctx());
    assert_ne!(a, b);
    assert_eq!(a.len(), 36);
    for (i, ch) in a.chars().enumerate() {
        if [8, 13, 18, 23].contains(&i) {
            assert_eq!(ch, '-');
        } else {
            assert!(ch.is_ascii_digit() || ('A'..='F').contains(&ch), "{a}");
        }
    }
    assert_eq!(a.as_bytes()[14], b'4');
    assert!(matches!(a.as_bytes()[19], b'8' | b'9' | b'A' | b'B'));
    assert_eq!(r("{uuid | lowercase}", &ctx()).to_uppercase().len(), 36);
}

// ---------------------------------------------------------------------------------- arguments

#[test]
fn named_argument() {
    let t = Template::parse("Hi {argument name=\"who\"}!");
    assert_eq!(t.arguments(), vec![ArgumentSpec { name: "who".into(), default: None, options: vec![] }]);
    assert_eq!(t.render(&ctx().with_argument("who", "World")).text, "Hi World!");
    assert_eq!(t.render(&ctx()).text, "Hi !");
}

#[test]
fn same_name_means_same_value() {
    let t = Template::parse("{argument name=\"x\"}-{argument name=\"x\"}");
    assert_eq!(t.arguments().len(), 1);
    assert_eq!(t.render(&ctx().with_argument("x", "v")).text, "v-v");
}

#[test]
fn unnamed_arguments_are_positional() {
    let t = Template::parse("{argument} and {argument}");
    let names: Vec<_> = t.arguments().into_iter().map(|a| a.name).collect();
    assert_eq!(names, ["argument1", "argument2"]);
    let c = ctx().with_argument("argument1", "salt").with_argument("argument2", "pepper");
    assert_eq!(t.render(&c).text, "salt and pepper");
}

#[test]
fn mixed_named_and_positional_arguments() {
    let t = Template::parse("{argument name=\"a\"} {argument} {argument name=\"a\"} {argument name=\"\"}");
    let names: Vec<_> = t.arguments().into_iter().map(|a| a.name).collect();
    assert_eq!(names, ["a", "argument1", "argument2"]);
}

#[test]
fn argument_defaults() {
    let t = Template::parse("{argument name=\"sport\" default=\"skiing\"}");
    assert_eq!(t.render(&ctx()).text, "skiing");
    assert_eq!(t.render(&ctx().with_argument("sport", "")).text, "skiing");
    assert_eq!(t.render(&ctx().with_argument("sport", "golf")).text, "golf");
    let unnamed = Template::parse("{argument default=\"happy\"}");
    assert_eq!(unnamed.arguments()[0].name, "argument1");
    assert_eq!(unnamed.arguments()[0].default.as_deref(), Some("happy"));
    assert_eq!(unnamed.render(&ctx()).text, "happy");
}

#[test]
fn argument_options_are_split_and_trimmed() {
    let t = Template::parse("{argument name=\"tone\" options=\"happy, sad,  professional ,,\"}");
    assert_eq!(t.arguments()[0].options, ["happy", "sad", "professional"]);
}

#[test]
fn repeated_argument_specs_merge() {
    let t = Template::parse("{argument name=\"x\"}/{argument name=\"x\" default=\"d\" options=\"1,2\"}");
    let specs = t.arguments();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].default.as_deref(), Some("d"));
    assert_eq!(specs[0].options, ["1", "2"]);
    // Both occurrences use the merged default.
    assert_eq!(t.render(&ctx()).text, "d/d");
}

#[test]
fn argument_names_are_trimmed_and_support_modifiers() {
    let t = Template::parse("{argument name=\" q \" | uppercase}");
    assert_eq!(t.arguments()[0].name, "q");
    assert_eq!(t.render(&ctx().with_argument("q", "loud")).text, "LOUD");
}

#[test]
fn argument_quoted_values_with_escapes() {
    let t = Template::parse(r#"{argument name="a" default="say \"hi\" \\o/"}"#);
    assert_eq!(t.render(&ctx()).text, r#"say "hi" \o/"#);
    let t = Template::parse(r#"{argument name="a" default="}"}"#);
    assert_eq!(t.render(&ctx()).text, "}");
    let t = Template::parse(r#"{argument name="a" default="a\nb"}"#);
    assert_eq!(t.render(&ctx()).text, r"a\nb");
}

// ----------------------------------------------------------------------------------- snippets

fn snippet_ctx() -> Context {
    let mut snippets = HashMap::new();
    snippets.insert("sig".to_owned(), "Best,\n{date}".to_owned());
    snippets.insert("loop".to_owned(), "<{snippet name=\"sig\"}>".to_owned());
    snippets.insert("cur".to_owned(), "a{cursor}b".to_owned());
    ctx().with_snippet_lookup(move |name| snippets.get(name).cloned())
}

#[test]
fn snippet_lookup() {
    let c = snippet_ctx();
    assert_eq!(r("{snippet name=\"sig\"}", &c), "Best,\n1 Jun 2022");
    assert_eq!(r("{snippet \"sig\"}", &c), "Best,\n1 Jun 2022");
    assert_eq!(r("[{snippet name=\"missing\"}]", &c), "[]");
    assert_eq!(r("[{snippet name=\"sig\"}]", &ctx()), "[]");
    assert_eq!(r("{snippet name=\"sig\" | uppercase}", &c), "BEST,\n1 JUN 2022");
}

#[test]
fn snippets_do_not_nest() {
    assert_eq!(r("{snippet name=\"loop\"}", &snippet_ctx()), "<>");
}

#[test]
fn referenced_snippet_cursor_is_ignored() {
    let out = Template::parse("x{snippet name=\"cur\"}y").render(&snippet_ctx());
    assert_eq!(out, Rendered { text: "xaby".into(), cursor: None });
    let out = Template::parse("x{snippet name=\"cur\"}y{cursor}").render(&snippet_ctx());
    assert_eq!(out.cursor, Some(4));
}

#[test]
fn snippet_without_name_is_literal() {
    assert_eq!(r("{snippet}", &snippet_ctx()), "{snippet}");
}

// --------------------------------------------------------------------------------- calculator

fn calc_ctx() -> Context {
    ctx().with_calculator(|expr| match expr {
        "2+2" => Some("4".into()),
        "21 * 2" => Some("42".into()),
        _ => None,
    })
}

#[test]
fn calculator_callback() {
    let c = calc_ctx();
    assert_eq!(r("{calculator expression=\"2+2\"}", &c), "4");
    assert_eq!(r("{calculator \"2+2\"}", &c), "4");
    assert_eq!(r("{calculator expr=\" 2+2 \"}", &c), "4");
    assert_eq!(r("[{calculator \"1/0\"}]", &c), "[]");
    assert_eq!(r("[{calculator}]", &c), "[]");
    assert_eq!(r("[{calculator \"2+2\"}]", &ctx()), "[]");
}

#[test]
fn calculator_expression_is_a_template() {
    let t = Template::parse("{calculator \"{argument name=n} * 2\"}");
    assert_eq!(t.arguments()[0].name, "n");
    assert!(t.requirements().arguments && t.requirements().calculator);
    assert_eq!(t.render(&calc_ctx().with_argument("n", "21")).text, "42");
}

// -------------------------------------------------------------------------------- browser tab

#[test]
fn browser_tab_is_an_unresolved_hook() {
    assert_eq!(r("[{browser-tab}]", &ctx()), "[]");
    assert_eq!(r("[{browser-tab format=\"text\" selector=\"a.author\"}]", &ctx()), "[]");
    let c = ctx().with_browser_tab(|req| Some(format!("{}|{}", req.format.as_deref()?, req.selector.as_deref()?)));
    assert_eq!(r("{browser-tab format=\"text\" selector=\"a.author\"}", &c), "text|a.author");
    assert!(Template::parse("{browser-tab}").requirements().browser_tab);
}

// ---------------------------------------------------------------------------------- modifiers

#[test]
fn each_modifier() {
    let c = ctx().with_clipboard(["  Foo \"Bar\"\n"]);
    assert_eq!(r("{clipboard | uppercase}", &c), "  FOO \"BAR\"\n");
    assert_eq!(r("{clipboard | lowercase}", &c), "  foo \"bar\"\n");
    assert_eq!(r("{clipboard | trim}", &c), "Foo \"Bar\"");
    assert_eq!(r("{clipboard | trim | percent-encode}", &c), "Foo%20%22Bar%22");
    assert_eq!(r("{clipboard | trim | json-stringify}", &c), r#""Foo \"Bar\"""#);
    assert_eq!(r("{clipboard | json-stringify}", &c), r#""  Foo \"Bar\"\n""#);
    assert_eq!(r("{clipboard | raw}", &c), "  Foo \"Bar\"\n");
}

#[test]
fn modifier_chains_apply_left_to_right() {
    let c = ctx().with_clipboard(["a\nb"]);
    assert_eq!(r("{clipboard | json-stringify | uppercase}", &c), r#""A\NB""#);
    assert_eq!(r("{clipboard | uppercase | json-stringify}", &c), r#""A\nB""#);
    let c = ctx().with_clipboard(["  Mixed Case  "]);
    assert_eq!(r("{clipboard | trim | uppercase}", &c), "MIXED CASE");
    assert_eq!(r("{clipboard|trim|lowercase}", &c), "mixed case");
}

#[test]
fn percent_encoding_details() {
    assert_eq!(percent_encode("a&b=c/d?é ~-._"), "a%26b%3Dc%2Fd%3F%C3%A9%20~-._");
    assert_eq!(percent_encode(""), "");
    assert_eq!(percent_encode("👋"), "%F0%9F%91%8B");
}

#[test]
fn modifiers_on_other_placeholders() {
    let c = ctx();
    assert_eq!(r("{date format=\"MMMM\" | uppercase}", &c), "JUNE");
    assert_eq!(r("{day | lowercase}", &c), "wednesday");
}

#[test]
fn unknown_modifier_or_misplaced_attribute_is_literal() {
    let c = ctx().with_clipboard(["x"]);
    assert_eq!(r("{clipboard | shout}", &c), "{clipboard | shout}");
    assert_eq!(r("{date | uppercase format=\"y\"}", &c), "{date | uppercase format=\"y\"}");
    assert_eq!(r("{clipboard |}", &c), "{clipboard |}");
}

// ----------------------------------------------------------------------------------- encoding

#[test]
fn default_encoding_is_none() {
    assert_eq!(ctx().default_encoding, Encoding::None);
    assert_eq!(r("{argument name=q}", &ctx().with_argument("q", "a b")), "a b");
}

#[test]
fn percent_encoding_by_default_for_quicklinks() {
    let c = ctx().with_encoding(Encoding::Percent).with_argument("q", "a b&c").with_clipboard(["x/y"]);
    assert_eq!(r("https://x.com/?q={argument name=\"q\"}", &c), "https://x.com/?q=a%20b%26c");
    assert_eq!(r("https://x.com/{clipboard}", &c), "https://x.com/x%2Fy");
    assert_eq!(r("https://x.com/{clipboard | raw}", &c), "https://x.com/x/y");
    assert_eq!(r("{argument name=\"q\" | percent-encode}", &c), "a%20b%26c");
    assert_eq!(r("{argument name=\"q\" | raw | uppercase}", &c), "A B&C");
    assert_eq!(r("{date}", &c), "1%20Jun%202022");
    assert_eq!(r("{argument name=\"q\" | json-stringify}", &c), "%22a%20b%26c%22");
    // Literal text and the cursor are never encoded.
    let out = Template::parse("a b{cursor}").render(&c);
    assert_eq!(out, Rendered { text: "a b".into(), cursor: Some(3) });
}

#[test]
fn nested_values_are_encoded_once() {
    let c = snippet_ctx().with_encoding(Encoding::Percent);
    assert_eq!(r("{snippet name=\"sig\"}", &c), "Best%2C%0A1%20Jun%202022");
}

// ------------------------------------------------------------------------------------ escapes

#[test]
fn backslash_brace_escapes() {
    let c = ctx();
    assert_eq!(r("\\{date}", &c), "{date}");
    assert_eq!(r("\\{date} {date}", &c), "{date} 1 Jun 2022");
    assert_eq!(r("a\\b", &c), "a\\b");
    assert_eq!(r("trailing\\", &c), "trailing\\");
    assert_eq!(r("\\\\{date}", &c), "\\{date}");
    assert_eq!(r("\\}", &c), "\\}");
}

#[test]
fn escape_round_trips() {
    for s in ["{date}", "\\{x}", "a{b}c", "{{date}}", "\\", "{", "}{", "{cursor}{argument}", "plain", "\\\\{"] {
        let t = Template::parse(&escape(s));
        assert!(!t.has_placeholders(), "{s}");
        assert_eq!(t.render(&ctx()).text, s);
    }
}

// --------------------------------------------------------------------------- literal fallback

#[test]
fn unknown_and_malformed_placeholders_stay_literal() {
    let c = ctx();
    for src in [
        "{foo}",
        "{ date}",
        "{date",
        "{date format=\"yyyy}",
        "{}",
        "{\"a\": 1}",
        "function() { return 1; }",
        "{DATE}",
        "{date\"x\"}",
        "{date format=\"yyyy\"format=\"MM\"}",
        "{date format}",
        "{date format=}",
        ".foo { cursor: pointer; }",
        "{uuid!}",
    ] {
        assert_eq!(r(src, &c), src, "{src}");
    }
}

#[test]
fn placeholders_inside_literal_braces() {
    let c = ctx();
    assert_eq!(r("{{date}}", &c), "{1 Jun 2022}");
    assert_eq!(r("{date}}", &c), "1 Jun 2022}");
    assert_eq!(r("{foo {date}}", &c), "{foo 1 Jun 2022}");
}

#[test]
fn whitespace_inside_placeholders() {
    let c = ctx();
    assert_eq!(r("{date   format=\"yyyy\"   }", &c), "2022");
    assert_eq!(r("{date\n  format = \"yyyy\"\n}", &c), "2022");
    assert_eq!(r("{date foo=bar}", &c), "1 Jun 2022");
}

// ------------------------------------------------------------------------------- requirements

#[test]
fn requirements_report_usage() {
    let req =
        Template::parse("{clipboard offset=2} {clipboard} {selection} {cursor} {date} {snippet name=x}").requirements();
    assert_eq!(
        req,
        Requirements {
            clipboard_depth: 3,
            selection: true,
            arguments: false,
            cursor: true,
            snippets: true,
            calculator: false,
            browser_tab: false,
            date: true,
        }
    );
}

// ------------------------------------------------------------------------------------ context

#[test]
fn context_debug_hides_contents() {
    let c = ctx().with_selection("secret-selection").with_clipboard(["secret-clip"]).with_argument("k", "secret-arg");
    let s = format!("{c:?}");
    assert!(!s.contains("secret"), "{s}");
    assert!(s.contains("clipboard_entries: 1"));
}

#[test]
fn live_context_uses_local_time_zone() {
    let c = Context::new();
    assert!(c.local_time_zone);
    assert!((chrono::Local::now().fixed_offset() - c.now).num_seconds().abs() < 5);
    // Rendering with offsets in the system time zone works (no panics, sensible output).
    let out = r("{date format=\"yyyy-MM-dd\" offset=\"+1d\"}", &c);
    assert_eq!(out.len(), 10);
}
