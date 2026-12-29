//! The model files.

/// The unpacked size of every file. The web server only tells the packed one.
pub(super) const SIZES: [(&str, u32); 23] = [
    ("nemotron-3/decoder.onnx", 5_344),
    ("nemotron-3/decoder.onnx.data", 15_023_232),
    ("nemotron-3/encoder.onnx", 2_519_266),
    ("nemotron-3/encoder.onnx.data", 339_719_104),
    ("nemotron-3/joint.onnx", 2_516),
    ("nemotron-3/joint.onnx.data", 9_498_752),
    ("nemotron-3/vocab.txt", 64_024),
    ("pocket-de-1/config.json", 1_052),
    ("pocket-de-1/juergen.safetensors", 6_096_696),
    ("pocket-de-1/model.q8.gguf", 128_741_024),
    ("pocket-de-1/tokenizer.json", 245_966),
    ("pocket-en-1/config.json", 1_123),
    ("pocket-en-1/juergen.safetensors", 4_065_688),
    ("pocket-en-1/model.q8.gguf", 24_667_520),
    ("pocket-en-1/tokenizer.json", 245_020),
    ("pocket-fr-1/config.json", 1_052),
    ("pocket-fr-1/juergen.safetensors", 6_096_696),
    ("pocket-fr-1/model.q8.gguf", 128_741_024),
    ("pocket-fr-1/tokenizer.json", 246_403),
    ("pocket-it-1/config.json", 1_052),
    ("pocket-it-1/juergen.safetensors", 6_096_696),
    ("pocket-it-1/model.q8.gguf", 128_741_024),
    ("pocket-it-1/tokenizer.json", 246_586),
];

/// The unpacked size of a file.
pub(super) fn size(name: &str) -> Result<u32, String> {
    let known = SIZES.iter().find(|(known, _)| *known == name);
    Ok(known.ok_or_else(|| format!("The size of {name} is not known"))?.1)
}
