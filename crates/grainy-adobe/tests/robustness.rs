use chrono::NaiveDate;
use grainy_adobe::develop;
use grainy_adobe::lua::{self, Key, Limits, Lua, Table};
use grainy_adobe::pyutil::{datetime_from_iso, json_repr};
use grainy_adobe::smart;
use serde_json::{json, Map, Value};
use std::time::{Duration, Instant};

#[test]
fn iso_week_seven_bytes_never_panics() {
    let dt = datetime_from_iso("2024W01").expect("valid ISO week date");
    assert_eq!(dt.naive.date(), NaiveDate::from_ymd_opt(2024, 1, 1).unwrap());
    assert!(datetime_from_iso("2024W99").is_none());
    assert!(datetime_from_iso("0000W00").is_none());
}

#[test]
fn deeply_nested_xmp_preset_is_rejected_without_stack_overflow() {
    let depth = 2500;
    let mut xmp = String::from(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" \
         xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\"><rdf:Description><crs:Look>",
    );
    for _ in 0..depth {
        xmp.push_str("<a>");
    }
    for _ in 0..depth {
        xmp.push_str("</a>");
    }
    xmp.push_str("</crs:Look></rdf:Description></rdf:RDF></x:xmpmeta>");
    let start = Instant::now();
    assert!(develop::from_xmp_bytes(xmp.as_bytes()).is_err());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn lua_long_string_near_match_is_linear_time() {
    let equals = "=".repeat(8000);
    let near = format!("]{}", "=".repeat(7999));
    let mut text = format!("return {{ a = [{equals}[");
    for _ in 0..80 {
        text.push_str(&near);
    }
    text.push_str(&format!("]{equals}] }}"));
    let start = Instant::now();
    let table = lua::parse(&text, Limits::default()).unwrap();
    assert!(table.contains_str("a"));
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn lua_hex_float_exponent_overflow_returns_error() {
    assert!(lua::parse("return { a = 0x1p99999999999999999999 }", Limits::default()).is_err());
    let underflow = lua::parse("return { a = 0x1p-99999999999999999999 }", Limits::default()).unwrap();
    assert_eq!(underflow.get_str("a"), Some(&Lua::Int(0)));
}

#[test]
fn develop_many_unsupported_keys_and_comma_packed_curve_are_bounded() {
    let mut table = Table::new();
    for i in 0..40_000 {
        table.set(Key::Str(format!("UnsupportedKey{i}")), Lua::Int(i as i128));
    }
    let start = Instant::now();
    let converted = develop::convert(&Lua::Table(table), None, false, None).unwrap();
    assert_eq!(converted.omitted.len(), 40_000);
    assert!(start.elapsed() < Duration::from_secs(2));

    let bomb = Lua::List(vec![Lua::Str("0,0".into()), Lua::Str(",".repeat(1_000_000))]);
    let start = Instant::now();
    assert!(develop::curve(&bomb).is_err());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn smart_rules_reject_non_finite_extreme_windows_and_deep_trees() {
    assert!(smart::finite(&Lua::Float(f64::NAN)).is_err());
    assert!(smart::finite(&Lua::Float(f64::INFINITY)).is_err());
    assert!(smart::finite(&Lua::Huge(f64::INFINITY)).is_err());

    let now = NaiveDate::from_ymd_opt(2026, 6, 15).unwrap().and_hms_opt(12, 0, 0).unwrap();
    let huge_past = json!({"operation": "inLast", "value": 1e18, "value_units": "years"});
    let (start, _) = smart::window(&huge_past, now).unwrap();
    assert_eq!(start, smart::Moment::Date(NaiveDate::from_ymd_opt(1, 1, 1).unwrap()));
    let huge_future = json!({"operation": "inLast", "value": -1e18, "value_units": "years"});
    assert!(smart::window(&huge_future, now).is_err());

    let mut rule = json!({"criteria": "rating", "operation": ">=", "value": 3});
    for _ in 0..120 {
        rule = json!({"combine": "intersect", "children": [rule]});
    }
    let mut photo = Map::new();
    photo.insert("path".into(), Value::String("/a.jpg".into()));
    photo.insert("rating".into(), json!(5));
    assert!(smart::evaluate(&rule, &photo, Some(now), None).is_err());
    assert!(smart::sql_condition(&rule).is_err());
    assert!(smart::time_dependent(&rule).is_err());
    assert!(smart::describe(&rule, 0).is_err());

    let mut deep_json = json!(1);
    for _ in 0..200 {
        deep_json = json!([deep_json]);
    }
    let _ = json_repr(&deep_json);
}

#[test]
fn fuzz_corrupted_lua_xmp_and_smart_inputs_fail_cleanly() {
    let lua_sample = b"s = { value = { settings = { Exposure2012 = 0.5, ToneCurvePV2012 = {0, 0, 255, 255} } } }";
    let xmp_sample = concat!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" ",
        "xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\">",
        "<rdf:Description crs:Exposure2012=\"+0.50\" crs:Contrast2012=\"10\"/></rdf:RDF></x:xmpmeta>"
    )
    .as_bytes();
    let smart_sample = b"s = { combine = \"intersect\", { criteria = \"rating\", operation = \">=\", value = 3 } }";

    let mut seed: u64 = 0xad0b_e123_4567_89ab;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        seed
    };
    let start = Instant::now();
    for cut in 0..=xmp_sample.len() {
        let _ = develop::from_xmp_bytes(&xmp_sample[..cut]);
    }
    for sample in [lua_sample.as_slice(), smart_sample.as_slice()] {
        for cut in 0..=sample.len() {
            if let Ok(text) = std::str::from_utf8(&sample[..cut]) {
                let _ = develop::from_lua(text);
                let _ = smart::translate(text);
            }
        }
    }
    for _ in 0..200 {
        for sample in [lua_sample.as_slice(), xmp_sample, smart_sample.as_slice()] {
            let mut buf = sample.to_vec();
            for _ in 0..(1 + next() % 6) {
                let idx = (next() as usize) % buf.len();
                buf[idx] = (next() & 0xff) as u8;
            }
            let _ = develop::from_xmp_bytes(&buf);
            if let Ok(text) = std::str::from_utf8(&buf) {
                let _ = develop::from_lua(text);
                let _ = smart::translate(text);
            }
        }
    }
    assert!(start.elapsed() < Duration::from_secs(5));
}
