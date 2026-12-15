#![no_main]
use jld_core::schema::Schema;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(schema) = Schema::from_toml(&String::from_utf8_lossy(data)) {
        assert_eq!(
            Schema::from_toml(&schema.to_toml().unwrap()).unwrap(),
            schema
        );
        let fp = schema.fingerprint();
        assert_eq!(fp.len(), 64);
        assert!(fp.bytes().all(|b| b.is_ascii_hexdigit()));
    }
});
