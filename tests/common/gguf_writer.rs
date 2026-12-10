//! Writes small synthetic GGUF files for tests (04-inference §3.2): real
//! layout (v3, metadata, tensor table, aligned data), fake weights.
#![allow(dead_code)]

pub enum V {
    U32(u32),
    U64(u64),
    Str(String),
    U32s(Vec<u32>),
    Strs(Vec<String>),
}

fn s(out: &mut Vec<u8>, t: &str) {
    out.extend((t.len() as u64).to_le_bytes());
    out.extend(t.as_bytes());
}

/// `tensors`: (name, byte size). Data is zeros.
pub fn gguf(kv: &[(&str, V)], tensors: &[(&str, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(b"GGUF");
    out.extend(3u32.to_le_bytes());
    out.extend((tensors.len() as u64).to_le_bytes());
    out.extend((kv.len() as u64).to_le_bytes());
    for (k, v) in kv {
        s(&mut out, k);
        match v {
            V::U32(x) => {
                out.extend(4u32.to_le_bytes());
                out.extend(x.to_le_bytes());
            }
            V::U64(x) => {
                out.extend(10u32.to_le_bytes());
                out.extend(x.to_le_bytes());
            }
            V::Str(x) => {
                out.extend(8u32.to_le_bytes());
                s(&mut out, x);
            }
            V::U32s(xs) => {
                out.extend(9u32.to_le_bytes());
                out.extend(4u32.to_le_bytes());
                out.extend((xs.len() as u64).to_le_bytes());
                for x in xs {
                    out.extend(x.to_le_bytes());
                }
            }
            V::Strs(xs) => {
                out.extend(9u32.to_le_bytes());
                out.extend(8u32.to_le_bytes());
                out.extend((xs.len() as u64).to_le_bytes());
                for x in xs {
                    s(&mut out, x);
                }
            }
        }
    }
    let mut off = 0u64;
    for (name, size) in tensors {
        s(&mut out, name);
        out.extend(1u32.to_le_bytes());
        out.extend(size.to_le_bytes());
        out.extend(0u32.to_le_bytes()); // type
        out.extend(off.to_le_bytes());
        off += size.div_ceil(32) * 32;
    }
    while out.len() % 32 != 0 {
        out.push(0);
    }
    out.resize(out.len() + off as usize, 0);
    out
}

/// A model with `layers` blocks: attention `attn` bytes and expert `exps`
/// bytes per layer (0 = dense), plus embeddings and an output head.
pub fn model(arch: &str, layers: u32, attn: u64, exps: u64, extra: Vec<(&str, V)>) -> Vec<u8> {
    let names: Vec<String> = (0..layers).flat_map(|l| {
        let mut v = vec![format!("blk.{l}.attn_q.weight")];
        if exps > 0 {
            v.push(format!("blk.{l}.ffn_up_exps.weight"));
        }
        v
    }).collect();
    let mut t: Vec<(&str, u64)> = vec![("token_embd.weight", 4096), ("output.weight", 2048)];
    for n in &names {
        t.push((n.as_str(), if n.contains("_exps") { exps } else { attn }));
    }
    let a = |k: &str| format!("{arch}.{k}");
    let keys = [a("block_count"), a("context_length"), a("embedding_length"), a("attention.head_count"), a("attention.head_count_kv")];
    let mut kv: Vec<(&str, V)> = vec![
        ("general.architecture", V::Str(arch.into())),
        ("general.name", V::Str("Synthetic".into())),
        (keys[0].as_str(), V::U32(layers)),
        (keys[1].as_str(), V::U64(4096)),
        (keys[2].as_str(), V::U32(256)),
        (keys[3].as_str(), V::U32(4)),
        (keys[4].as_str(), V::U32(2)),
        ("tokenizer.ggml.tokens", V::Strs((0..300).map(|i| format!("tok{i}")).collect())),
    ];
    kv.extend(extra);
    gguf(&kv, &t)
}
