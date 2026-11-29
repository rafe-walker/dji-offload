#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    dji_offload_fuzz::api::config_set(data);
});
