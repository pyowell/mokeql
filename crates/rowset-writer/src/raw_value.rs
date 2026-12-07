//! The writer's bytes as a `Box<RawValue>`, without parsing them again.

use serde_json::value::RawValue;

/// Bytes the writer wrote, as a `Box<RawValue>`.
///
/// `serde_json` only builds a `Box<RawValue>` by checking its text (a parse
/// of the whole value) or by serializing into it; both cost about as much as
/// the write itself on a large response. The writer's output is valid JSON
/// by construction: every value goes through `serde_json`, every key and
/// constant was serialized by `serde_json` when the shape was built, and the
/// rest is ASCII punctuation and base64. So this skips the check. Debug
/// builds (every test) still make it.
pub(crate) fn into_raw_value(out: Vec<u8>) -> Box<RawValue> {
    debug_assert!(
        serde_json::from_slice::<serde::de::IgnoredAny>(&out).is_ok(),
        "the writer wrote invalid JSON: {}",
        String::from_utf8_lossy(&out)
    );
    // SAFETY: the bytes are UTF-8: everything above comes from `str`s and
    // `serde_json`'s output, which is UTF-8.
    let json: Box<str> = unsafe { String::from_utf8_unchecked(out) }.into_boxed_str();
    // SAFETY: `RawValue` is `#[repr(transparent)]` over `str`; this is the
    // conversion `serde_json` makes itself (`RawValue::from_owned`, which is
    // private), and the text is valid JSON (above). `raw_value_is_a_str`
    // checks the layout this relies on.
    unsafe { std::mem::transmute::<Box<str>, Box<RawValue>>(json) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_value_is_a_str() {
        assert_eq!(
            std::mem::size_of::<Box<RawValue>>(),
            std::mem::size_of::<Box<str>>()
        );
        let raw = into_raw_value(r#"{"a":[1,"é"]}"#.as_bytes().to_vec());
        assert_eq!(raw.get(), r#"{"a":[1,"é"]}"#);
        let checked = RawValue::from_string(raw.get().to_owned()).unwrap();
        assert_eq!(
            serde_json::to_string(&raw).unwrap(),
            serde_json::to_string(&checked).unwrap()
        );

        // The other way round: a `Box<RawValue>` serde_json built itself is a `Box<str>` of
        // the same text, at the same address, with the same length (the pointer metadata).
        let text = r#"[true,{"b":null}]"#;
        let built = RawValue::from_string(text.to_owned()).unwrap();
        let address = std::ptr::from_ref::<RawValue>(&built).cast::<u8>();
        let length = std::mem::size_of_val::<RawValue>(&built);
        // SAFETY: the conversion `into_raw_value` relies on, reversed; this test checks it.
        let back = unsafe { std::mem::transmute::<Box<RawValue>, Box<str>>(built) };
        assert_eq!(&*back, text);
        assert_eq!(back.as_ptr(), address);
        assert_eq!(back.len(), length);
        assert_eq!(
            std::mem::align_of_val::<str>(&back),
            std::mem::align_of_val::<RawValue>(&*raw)
        );
    }
}
