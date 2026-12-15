#![no_main]
use jld_core::id::{IdParts, decode, encode};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = decode(&String::from_utf8_lossy(data));
    if data.len() < 28 {
        return;
    }
    let parts = IdParts {
        collection: data[..16].try_into().unwrap(),
        generation: u32::from_be_bytes(data[16..20].try_into().unwrap()),
        offset: u64::from_be_bytes(data[20..28].try_into().unwrap()),
        path: String::from_utf8_lossy(&data[28..]).into_owned(),
    };
    let id = encode(
        parts.collection,
        &parts.path,
        parts.generation,
        parts.offset,
    );
    assert_eq!(decode(&id).unwrap(), parts);
});
