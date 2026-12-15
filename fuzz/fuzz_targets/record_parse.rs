#![no_main]
use jld_core::record::{Record, Scalar, extract, parse_pointer};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(rec) = Record::parse(data) {
        for (ptr, value) in rec.string_leaves() {
            parse_pointer(&ptr).unwrap();
            assert_eq!(rec.values(&ptr).unwrap(), [Scalar::Str(value)]);
        }
        for schema in jld_fuzz::SCHEMAS.iter() {
            extract(&rec, schema);
        }
    }
});
