#![no_main]
use jld_core::filter::{matches_scalar, parse_filter, validate_filters};
use jld_core::record::Scalar;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let s = String::from_utf8_lossy(data);
    if let Ok(f) = parse_filter(&s) {
        assert_eq!(parse_filter(&f.to_string()).unwrap(), f);
        for schema in jld_fuzz::SCHEMAS.iter() {
            let _ = validate_filters(schema, std::slice::from_ref(&f));
        }
        assert!(!matches_scalar(&f, None));
        for value in [
            Scalar::Int(0),
            Scalar::Bool(true),
            Scalar::Str(&s),
            Scalar::Null,
            Scalar::UInt(u64::MAX),
            Scalar::Float(0.5),
        ] {
            std::hint::black_box(matches_scalar(&f, Some(value)));
        }
    }
});
