#![no_main]
use jld_core::record::{build_pointer, escape_token, parse_pointer};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let s = String::from_utf8_lossy(data);
    if let Ok(tokens) = parse_pointer(&s) {
        let refs: Vec<_> = tokens.iter().map(String::as_str).collect();
        assert_eq!(build_pointer(&refs), s);
    }
    assert_eq!(
        parse_pointer(&format!("/{}", escape_token(&s))).unwrap(),
        [s.as_ref()]
    );
});
