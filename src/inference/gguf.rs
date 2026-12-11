//! Model file headers (spec 04-inference §3.2, decision 0034): the GGUF
//! metadata and tensor table, read without loading weights. Every length in
//! the file is checked against the file size and `limits.gguf_*` before it is
//! used, so a damaged or hostile file ends as an error, never a panic or a
//! huge allocation. Read-only; results are cached per path, size and time.

use serde::Serialize;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

const MAGIC: &[u8; 4] = b"GGUF";
/// Numeric arrays longer than this are skipped (per-layer values are far
/// shorter; token lists are far longer).
const KEEP_ARRAY: u64 = 4096;

/// What one model (all its shards) says about itself.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct GgufInfo {
    pub architecture: String,
    pub name: Option<String>,
    pub file_type: Option<u32>,
    pub layers: u32,
    pub native_ctx: Option<u64>,
    pub embedding: Option<u64>,
    pub head_count: Option<u64>,
    /// KV heads per layer (0 for layers without attention).
    #[serde(skip)]
    pub head_count_kv: Vec<u64>,
    pub key_length: Option<u64>,
    pub value_length: Option<u64>,
    pub experts: u32,
    pub experts_used: u32,
    pub has_template: bool,
    /// The chat template mentions thinking (`enable_thinking`, `<think>`).
    pub thinking_template: bool,
    pub shards: u32,
    /// Every tensor's bytes, all shards.
    pub weights_bytes: u64,
    /// Expert tensors (`_exps`), all layers.
    pub expert_bytes: u64,
    /// Per layer: bytes of non-expert tensors, and of expert tensors.
    #[serde(skip)]
    pub layer_bytes: Vec<u64>,
    #[serde(skip)]
    pub layer_expert_bytes: Vec<u64>,
    /// Tensors outside the layers: input embeddings (kept on the CPU by
    /// llama.cpp) and the rest (output head, norms).
    #[serde(skip)]
    pub embd_bytes: u64,
    #[serde(skip)]
    pub other_bytes: u64,
}

impl GgufInfo {
    /// Bytes per KV head of one token, keys plus values (in values, not bytes).
    pub fn kv_width(&self) -> u64 {
        let head = match (self.embedding, self.head_count) {
            (Some(e), Some(h)) if h > 0 => e / h,
            _ => 0,
        };
        self.key_length.unwrap_or(head) + self.value_length.unwrap_or(head)
    }
}

/// The header's limits (`limits.gguf_header_max_mb`, `gguf_max_entries`).
#[derive(Debug, Clone, Copy)]
pub struct Bounds {
    pub header_max_bytes: u64,
    pub max_entries: u64,
}

#[derive(Debug)]
enum Val {
    Int(i128),
    Float(f64),
    Str(String),
    Ints(Vec<i128>),
    Skipped,
}

impl Val {
    fn int(&self) -> Option<u64> {
        match self {
            Val::Int(i) if *i >= 0 => u64::try_from(*i).ok(),
            Val::Float(f) if *f >= 0.0 => Some(*f as u64),
            _ => None,
        }
    }
}

fn damaged(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

struct Reader {
    r: BufReader<File>,
    pos: u64,
    /// The file's real size (for a remote prefix, the whole file's).
    len: u64,
    /// Bytes actually present (a remote prefix may hold fewer than `len`).
    avail: u64,
    bounds: Bounds,
}

/// A read past the bytes fetched so far: fetch more and read again.
fn short() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "need more of the file")
}

impl Reader {
    fn bytes<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut b = [0u8; N];
        if self.pos + N as u64 > self.avail && self.avail < self.len {
            return Err(short());
        }
        self.r.read_exact(&mut b).map_err(|_| damaged("the file ends inside its header"))?;
        self.pos += N as u64;
        if self.pos > self.bounds.header_max_bytes {
            return Err(damaged("the header is larger than any real model's"));
        }
        Ok(b)
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }
    /// A length that must fit in what is left of the file and the header.
    fn checked_len(&self, n: u64, unit: u64) -> io::Result<u64> {
        let need = n.checked_mul(unit).ok_or_else(|| damaged("a length overflows"))?;
        let end = self.pos.checked_add(need).ok_or_else(|| damaged("a length overflows"))?;
        if end > self.len {
            return Err(damaged("a length points past the end of the file"));
        }
        if end > self.bounds.header_max_bytes {
            return Err(damaged("the header is larger than any real model's"));
        }
        Ok(need)
    }
    fn skip(&mut self, n: u64) -> io::Result<()> {
        let n = self.checked_len(n, 1)?;
        // Within the buffer when it can: token lists are many small skips.
        self.r.seek_relative(n as i64)?;
        self.pos += n;
        Ok(())
    }
    fn string(&mut self) -> io::Result<String> {
        let n = self.u64()?;
        let n = self.checked_len(n, 1)? as usize;
        let mut b = vec![0u8; n];
        if self.pos + n as u64 > self.avail && self.avail < self.len {
            return Err(short());
        }
        self.r.read_exact(&mut b).map_err(|_| damaged("the file ends inside a string"))?;
        self.pos += n as u64;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }
    fn skip_string(&mut self) -> io::Result<()> {
        let n = self.u64()?;
        self.skip(n)
    }

    /// Size of a fixed-width value type, or None for strings and arrays.
    fn width(t: u32) -> io::Result<Option<u64>> {
        Ok(match t {
            0 | 1 | 7 => Some(1),
            2 | 3 => Some(2),
            4..=6 => Some(4),
            10..=12 => Some(8),
            8 | 9 => None,
            _ => return Err(damaged(format!("unknown value type {t}"))),
        })
    }

    fn scalar(&mut self, t: u32) -> io::Result<Val> {
        Ok(match t {
            0 => Val::Int(self.bytes::<1>()?[0] as i128),
            1 => Val::Int(self.bytes::<1>()?[0] as i8 as i128),
            2 => Val::Int(u16::from_le_bytes(self.bytes()?) as i128),
            3 => Val::Int(i16::from_le_bytes(self.bytes()?) as i128),
            4 => Val::Int(self.u32()? as i128),
            5 => Val::Int(i32::from_le_bytes(self.bytes()?) as i128),
            6 => Val::Float(f32::from_le_bytes(self.bytes()?) as f64),
            7 => Val::Int((self.bytes::<1>()?[0] != 0) as i128),
            10 => Val::Int(self.u64()? as i128),
            11 => Val::Int(i64::from_le_bytes(self.bytes()?) as i128),
            12 => Val::Float(f64::from_le_bytes(self.bytes()?)),
            8 => Val::Str(self.string()?),
            _ => return Err(damaged(format!("unexpected value type {t}"))),
        })
    }

    fn value(&mut self, keep_string: bool) -> io::Result<Val> {
        let t = self.u32()?;
        if t == 8 && !keep_string {
            self.skip_string()?;
            return Ok(Val::Skipped);
        }
        if t != 9 {
            return self.scalar(t);
        }
        let et = self.u32()?;
        let n = self.u64()?;
        match Self::width(et)? {
            Some(w) if n <= KEEP_ARRAY && et != 6 && et != 12 => {
                self.checked_len(n, w)?;
                let mut out = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    match self.scalar(et)? {
                        Val::Int(i) => out.push(i),
                        _ => return Err(damaged("a numeric array holds something else")),
                    }
                }
                Ok(Val::Ints(out))
            }
            Some(w) => {
                let bytes = self.checked_len(n, w)?;
                self.skip(bytes)?;
                Ok(Val::Skipped)
            }
            None if et == 8 => {
                // Each string has at least its 8-byte length.
                self.checked_len(n, 8)?;
                for _ in 0..n {
                    self.skip_string()?;
                }
                Ok(Val::Skipped)
            }
            None => Err(damaged("nested arrays are not part of the format")),
        }
    }
}

/// One file: metadata and tensors (name, offset).
struct Shard {
    meta: HashMap<String, Val>,
    tensors: Vec<(String, u64)>,
    data_start: u64,
    file_len: u64,
}

/// `declared`: the whole file's size when `path` holds only its start.
fn read_shard(path: &Path, bounds: Bounds, declared: Option<u64>) -> io::Result<Shard> {
    let f = File::open(path)?;
    let avail = f.metadata()?.len();
    let len = declared.unwrap_or(avail).max(avail);
    let mut r = Reader { r: BufReader::with_capacity(1 << 16, f), pos: 0, len, avail, bounds };
    if &r.bytes::<4>()? != MAGIC {
        return Err(damaged("not a GGUF file (wrong magic)"));
    }
    let version = r.u32()?;
    if !(2..=3).contains(&version) {
        return Err(damaged(format!("GGUF version {version} is not supported")));
    }
    let n_tensors = r.u64()?;
    let n_kv = r.u64()?;
    if n_tensors.saturating_add(n_kv) > bounds.max_entries {
        return Err(damaged("more entries than any real model has"));
    }
    let mut meta = HashMap::new();
    for _ in 0..n_kv {
        let key = r.string()?;
        let keep = key == "general.architecture" || key == "general.name" || key == "tokenizer.chat_template";
        let v = r.value(keep)?;
        meta.insert(key, v);
    }
    let mut tensors = Vec::with_capacity(n_tensors.min(65536) as usize);
    for _ in 0..n_tensors {
        let name = r.string()?;
        let dims = r.u32()?;
        if dims > 8 {
            return Err(damaged(format!("tensor {name} has {dims} dimensions")));
        }
        r.skip(dims as u64 * 8)?;
        let _type = r.u32()?;
        let offset = r.u64()?;
        tensors.push((name, offset));
    }
    let align = meta.get("general.alignment").and_then(Val::int).filter(|a| *a > 0 && a.is_power_of_two()).unwrap_or(32);
    let data_start = r.pos.div_ceil(align) * align;
    if data_start > len {
        return Err(damaged("the tensor data starts past the end of the file"));
    }
    Ok(Shard { meta, tensors, data_start, file_len: len })
}

/// `…-00001-of-00003.gguf` → every shard's path; any other name → itself.
fn shard_paths(path: &Path, count: u32) -> Vec<PathBuf> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let re = regex::Regex::new(r"-(\d{5})-of-(\d{5})\.gguf$").expect("static regex");
    match re.captures(name) {
        Some(c) if count > 1 => (1..=count)
            .map(|i| {
                let n = format!("{}-{i:05}-of-{}.gguf", &name[..c.get(0).unwrap().start()], &c[2]);
                path.with_file_name(n)
            })
            .collect(),
        _ => vec![path.to_path_buf()],
    }
}

/// Layer index of `blk.<n>.…`.
fn layer_of(name: &str) -> Option<usize> {
    name.strip_prefix("blk.")?.split('.').next()?.parse().ok()
}

/// Read a model's header (every shard of a split model). Not cached.
pub fn read(path: &Path, bounds: Bounds) -> io::Result<GgufInfo> {
    let first = read_shard(path, bounds, None)?;
    let count = first.meta.get("split.count").and_then(Val::int).unwrap_or(1).clamp(1, 512) as u32;
    let mut shards = vec![first];
    for p in shard_paths(path, count).into_iter().skip(1) {
        shards.push(read_shard(&p, bounds, None).map_err(|e| damaged(format!("{}: {e}", p.display())))?);
    }
    assemble(shards)
}

/// The header of a remote model from the start of each shard, fetched into
/// local files: `(prefix file, the shard's real size)`. An `UnexpectedEof`
/// error means a prefix is too short: fetch more and call again.
pub fn read_prefixes(parts: &[(PathBuf, u64)], bounds: Bounds) -> io::Result<GgufInfo> {
    let mut shards = Vec::new();
    for (p, size) in parts {
        shards.push(read_shard(p, bounds, Some(*size))?);
    }
    if shards.is_empty() {
        return Err(damaged("no file"));
    }
    assemble(shards)
}

fn assemble(shards: Vec<Shard>) -> io::Result<GgufInfo> {
    let count = shards.len() as u32;

    let meta = &shards[0].meta;
    let architecture = match meta.get("general.architecture") {
        Some(Val::Str(s)) if !s.is_empty() => s.clone(),
        _ => return Err(damaged("no general.architecture")),
    };
    let a = |k: &str| meta.get(&format!("{architecture}.{k}"));
    let ai = |k: &str| a(k).and_then(Val::int);
    let layers = ai("block_count").unwrap_or(0).min(100_000) as u32;
    let head_count_kv = match a("attention.head_count_kv") {
        Some(Val::Ints(v)) => v.iter().map(|x| (*x).max(0) as u64).collect(),
        Some(v) => vec![v.int().unwrap_or(0); layers as usize],
        None => vec![ai("attention.head_count").unwrap_or(0); layers as usize],
    };
    let mut head_count_kv = head_count_kv;
    head_count_kv.resize(layers as usize, 0);
    // Hybrid models: only some layers have attention (and a KV cache); the
    // rest keep a small fixed state.
    if let Some(n) = ai("full_attention_interval").filter(|n| *n > 1) {
        for (i, h) in head_count_kv.iter_mut().enumerate() {
            if !(i as u64 + 1).is_multiple_of(n) {
                *h = 0;
            }
        }
    }
    if let Some(Val::Ints(rec)) = a("attention.recurrent_layers") {
        for (h, r) in head_count_kv.iter_mut().zip(rec) {
            if *r != 0 {
                *h = 0;
            }
        }
    }
    let template = match meta.get("tokenizer.chat_template") {
        Some(Val::Str(s)) => Some(s.as_str()),
        _ => None,
    };
    let mut info = GgufInfo {
        name: match meta.get("general.name") {
            Some(Val::Str(s)) => Some(s.clone()),
            _ => None,
        },
        file_type: meta.get("general.file_type").and_then(Val::int).map(|v| v as u32),
        layers,
        native_ctx: ai("context_length"),
        embedding: ai("embedding_length"),
        head_count: ai("attention.head_count"),
        head_count_kv,
        key_length: ai("attention.key_length"),
        value_length: ai("attention.value_length"),
        experts: ai("expert_count").unwrap_or(0) as u32,
        experts_used: ai("expert_used_count").unwrap_or(0) as u32,
        has_template: template.is_some(),
        thinking_template: template.is_some_and(|t| t.contains("enable_thinking") || t.contains("<think>")),
        shards: count,
        layer_bytes: vec![0; layers as usize],
        layer_expert_bytes: vec![0; layers as usize],
        architecture,
        ..GgufInfo::default()
    };

    for s in &shards {
        let data_len = s.file_len - s.data_start;
        let mut order: Vec<&(String, u64)> = s.tensors.iter().collect();
        order.sort_by_key(|t| t.1);
        for (i, (name, off)) in order.iter().enumerate() {
            let end = order.get(i + 1).map(|t| t.1).unwrap_or(data_len);
            if *off > data_len || end < *off {
                return Err(damaged(format!("tensor {name} lies outside the file")));
            }
            let size = end - off;
            info.weights_bytes += size;
            let expert = name.contains("_exps");
            match layer_of(name).filter(|l| *l < info.layer_bytes.len()) {
                Some(l) if expert => {
                    info.layer_expert_bytes[l] += size;
                    info.expert_bytes += size;
                }
                Some(l) => info.layer_bytes[l] += size,
                // Input embeddings (also per-layer ones) stay on the CPU.
                None if name.contains("token_embd") => info.embd_bytes += size,
                None => info.other_bytes += size,
            }
        }
    }
    Ok(info)
}

type CacheKey = (PathBuf, u64, Option<SystemTime>);
fn cache() -> &'static Mutex<HashMap<CacheKey, Result<GgufInfo, String>>> {
    static C: OnceLock<Mutex<HashMap<CacheKey, Result<GgufInfo, String>>>> = OnceLock::new();
    C.get_or_init(Mutex::default)
}

/// [`read`], cached per path, size and modified time. `Err` is the reason the
/// file counts as damaged (or can't be opened).
pub fn read_cached(path: &Path, bounds: Bounds) -> Result<GgufInfo, String> {
    let md = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let key = (path.to_path_buf(), md.len(), md.modified().ok());
    if let Some(hit) = cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return hit.clone();
    }
    let res = read(path, bounds).map_err(|e| e.to_string());
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    c.retain(|k, _| k.0 != key.0);
    c.insert(key, res.clone());
    res
}

/// Bounds from `config.json` limits.
pub fn bounds(cfg: &crate::profile::config::AppConfig) -> Bounds {
    Bounds {
        header_max_bytes: cfg.limits.gguf_header_max_mb.saturating_mul(1024 * 1024),
        max_entries: cfg.limits.gguf_max_entries,
    }
}
