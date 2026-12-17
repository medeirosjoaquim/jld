#![no_main]
use jld_core::record::{Record, Scalar, extract, parse_pointer};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(rec) = Record::parse(data) {
        for (ptr, value) in rec.string_leaves() {
            parse_pointer(&ptr).unwrap();
            // A key that is literally `*` is written as the pointer token `*`, which the
            // query grammar defines as "every member", so such a leaf is reached together
            // with its siblings and cannot be addressed on its own.
            let under_wildcard_key = ptr.split('/').skip(1).any(|t| t == "*");
            let values = rec.values(&ptr).unwrap();
            if under_wildcard_key {
                assert!(values.contains(&Scalar::Str(value)));
            } else {
                assert_eq!(values, [Scalar::Str(value)]);
            }
        }
        for schema in jld_fuzz::SCHEMAS.iter() {
            extract(&rec, schema);
        }
    }
});
