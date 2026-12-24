//! A message that a device understands means the same to the next one. Whatever comes
//! after it stays untouched.

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use sayw_net::{fuzzing::pass_on, message::MAX_BYTES};
use tokio::runtime::{Builder, Runtime};

static RUNTIME: LazyLock<Runtime> =
    LazyLock::new(|| Builder::new_current_thread().build().unwrap());

const REST: &[u8] = b"the next message";

fuzz_target!(|text: &[u8]| {
    let text = &text[..text.len().min(MAX_BYTES.into())];
    let length = u16::try_from(text.len()).unwrap().to_be_bytes();
    let stream = [&length, text, REST].concat();
    for (kind, message) in RUNTIME.block_on(pass_on(&stream)).into_iter().enumerate() {
        let Ok((written, left)) = message else {
            continue;
        };
        assert_eq!(left, REST.len());
        let [first, second, third, fourth] = RUNTIME.block_on(pass_on(&written));
        let again = [first, second, third, fourth]
            .into_iter()
            .nth(kind)
            .unwrap();
        assert_eq!(again.unwrap(), (written, 0));
    }
});
