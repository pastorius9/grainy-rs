use std::io::Cursor;
use std::time::{Duration, Instant};

use grainy_mcp::check::{check, pattern_matches};
use grainy_mcp::images::{self, Cell};
use grainy_mcp::pillow::{self, Rgb};
use grainy_mcp::protocol::Protocol;
use grainy_mcp::service::Semaphore;
use grainy_mcp::stdio;
use grainy_mcp::tools::{ToolResult, Tools};
use serde_json::{json, Value};

struct EmptyTools;
impl Tools for EmptyTools {
    fn definitions(&self) -> &[Value] {
        &[]
    }
    fn call(&self, _name: &str, _arguments: &Value, _modern: bool, _deadline: Instant) -> ToolResult {
        Ok(json!({"content": []}))
    }
}

#[test]
fn check_resists_redos_and_large_unique_items() {
    let start = Instant::now();
    let evil_pattern = format!("{}b", "a+".repeat(25));
    let evil_input = "a".repeat(40);
    assert!(!pattern_matches(&evil_pattern, &evil_input));
    assert!(start.elapsed() < Duration::from_secs(1), "pattern_matches took {:?}", start.elapsed());

    let schema = json!({"type": "array", "uniqueItems": true});
    let big: Vec<Value> = (0..10_000).map(|i| json!(i)).collect();
    let start = Instant::now();
    assert!(check(&schema, &Value::Array(big), "items").is_ok());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn stdio_bounds_oversized_and_invalid_utf8_lines() {
    let protocol = Protocol::new("0.5.4");
    let tools = EmptyTools;
    let mut payload = vec![b'x'; grainy_mcp::http::MAX_BODY + 512];
    payload.push(b'\n');
    payload.extend_from_slice(&[0xff, 0xfe, b'\n']);
    payload.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n");

    let mut out = Vec::new();
    stdio::serve(Cursor::new(payload), &mut out, &protocol, &tools).unwrap();
    let text = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].contains("-32700"));
    assert!(lines[1].contains("-32700"));
    assert!(lines[2].contains("\"id\":1"));
}

#[test]
fn pillow_and_images_handle_zero_dims_and_huge_captions() {
    let empty = Rgb::zeros((0, 0, 3));
    assert_eq!(pillow::resample(&empty, 0, 0, [0.0, 0.0, 0.0, 0.0]).dim(), (0, 0, 3));
    assert_eq!(pillow::resample(&empty, 4, 4, [f32::NAN, 0.0, 1.0, 1.0]).dim(), (4, 4, 3));
    assert_eq!(pillow::reduce(&empty, 0, 0, [0, 0, 0, 0]).dim(), (0, 0, 3));
    assert_eq!(pillow::resize(&empty, 4, 4, Some(f64::NAN)).dim(), (4, 4, 3));
    assert_eq!(pillow::thumbnail(&empty, (0, 0)).dim(), (0, 0, 3));
    assert!(images::encode(&empty, 80).is_err());

    // Zero cell size and empty pixel image in contact_sheet must not panic.
    let cell = Cell { id: 1, pixels: Some(empty), label: "a".repeat(20_000) };
    assert_eq!(images::contact_sheet(std::slice::from_ref(&cell), 0, true).dim(), (0, 0, 3));

    // Huge caption must truncate in O(log N), not O(N^2).
    let start = Instant::now();
    let sheet = images::contact_sheet(&[cell], 120, true);
    assert_eq!(sheet.dim(), (120, 120, 3));
    assert!(start.elapsed() < Duration::from_secs(2), "contact_sheet took {:?}", start.elapsed());
}

#[test]
fn semaphore_handles_non_finite_timeout() {
    let sem = Semaphore::new(0);
    assert!(!sem.acquire(f64::NAN));
    assert!(!sem.acquire(f64::NEG_INFINITY));
    assert!(!sem.acquire(-5.0));
}
