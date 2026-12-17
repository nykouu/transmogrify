//! Reads weights out of PyTorch files (`.pth`, `.pt`, `.bin`).
//!
//! Such a file is a zip archive with the numbers and a Python pickle that
//! describes them. A pickle is a small program that can do anything when
//! Python loads it, and voices come from strangers. This understands only
//! what describes tensors and plain values; nothing is ever run, and
//! everything else in the file becomes [`Value::Other`].

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read as _};
use std::path::Path;

use anyhow::{anyhow, bail, Context as _, Result};
use zip::ZipArchive;

/// Descriptions are some hundred kilobytes.
const MAX_DESCRIPTION: u64 = 16 * 1024 * 1024;
/// More numbers than any single tensor of these networks has.
const MAX_NUMBERS: usize = 100_000_000;

/// Something in the file. Collections live in [`Checkpoint::lists`], so a
/// file cannot nest them deep enough to exhaust the stack.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Text(String),
    /// A tuple or list.
    List(usize),
    /// Keys and values in turn.
    Dict(usize),
    Tensor(usize),
    Storage {
        key: String,
        kind: Kind,
    },
    Global(Global),
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Global {
    Dict,
    Tensor,
    Parameter,
    Storage(Kind),
}

/// How numbers are stored.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Half,
    Float,
    Double,
    Long,
}

impl Kind {
    fn bytes(self) -> usize {
        match self {
            Self::Half => 2,
            Self::Float => 4,
            Self::Double | Self::Long => 8,
        }
    }
}

#[derive(Debug, Clone)]
struct Tensor {
    key: String,
    kind: Kind,
    offset: usize,
    shape: Vec<usize>,
    strides: Vec<usize>,
}

/// An open model file.
pub struct Checkpoint {
    archive: ZipArchive<BufReader<File>>,
    folder: String,
    lists: Vec<Vec<Value>>,
    tensors: Vec<Tensor>,
    root: Value,
}

impl Checkpoint {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let mut archive =
            ZipArchive::new(BufReader::new(file)).context("this is not a PyTorch model")?;
        let name = archive
            .file_names()
            .find(|name| name.ends_with("/data.pkl"))
            .ok_or_else(|| anyhow!("this is not a PyTorch model"))?
            .to_string();
        let mut description = Vec::new();
        archive
            .by_name(&name)?
            .take(MAX_DESCRIPTION + 1)
            .read_to_end(&mut description)?;
        if description.len() as u64 > MAX_DESCRIPTION {
            bail!("the model's description is too long");
        }
        let mut reader = Reader {
            rest: &description,
            stack: Vec::new(),
            marks: Vec::new(),
            memo: HashMap::new(),
            lists: Vec::new(),
            tensors: Vec::new(),
        };
        let root = reader.run().context("the model file is damaged")?;
        let (lists, tensors) = (reader.lists, reader.tensors);
        Ok(Self {
            archive,
            folder: name.trim_end_matches("data.pkl").to_string(),
            lists,
            tensors,
            root,
        })
    }

    pub fn root(&self) -> &Value {
        &self.root
    }

    /// What a dictionary holds under `name`. Of duplicates, the last counts.
    pub fn get(&self, dict: &Value, name: &str) -> Option<&Value> {
        let Value::Dict(at) = dict else { return None };
        self.lists[*at]
            .as_chunks::<2>()
            .0
            .iter()
            .rev()
            .find(|[key, _]| matches!(key, Value::Text(key) if key == name))
            .map(|[_, value]| value)
    }

    /// The entries of a tuple or list.
    pub fn list(&self, value: &Value) -> Option<&[Value]> {
        match value {
            Value::List(at) => Some(&self.lists[*at]),
            _ => None,
        }
    }

    /// All tensors in a dictionary, by name.
    pub fn tensors(&self, dict: &Value) -> HashMap<String, usize> {
        let Value::Dict(at) = dict else {
            return HashMap::new();
        };
        self.lists[*at]
            .as_chunks::<2>()
            .0
            .iter()
            .filter_map(|entry| match entry {
                [Value::Text(name), Value::Tensor(tensor)] => Some((name.clone(), *tensor)),
                _ => None,
            })
            .collect()
    }

    /// Reads a tensor; returns its shape and its numbers in order.
    pub fn read(&mut self, tensor: usize) -> Result<(Vec<usize>, Vec<f32>)> {
        let Tensor {
            key,
            kind,
            offset,
            shape,
            strides,
        } = self.tensors[tensor].clone();
        let damaged = || anyhow!("the model file is damaged");
        let count = shape
            .iter()
            .try_fold(1usize, |all, n| all.checked_mul(*n))
            .filter(|count| *count <= MAX_NUMBERS)
            .ok_or_else(damaged)?;
        if count == 0 {
            return Ok((shape, Vec::new()));
        }
        // The last number used, counted from the start of the storage.
        let last = shape
            .iter()
            .zip(&strides)
            .try_fold(offset, |at, (n, step)| {
                (n - 1).checked_mul(*step)?.checked_add(at)
            })
            .filter(|last| *last < MAX_NUMBERS)
            .ok_or_else(damaged)?;
        let needed = (last + 1) * kind.bytes();
        let mut bytes = Vec::new();
        self.archive
            .by_name(&format!("{}data/{key}", self.folder))
            .map_err(|_| damaged())?
            .take(needed as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() < needed {
            return Err(damaged());
        }
        let number = |at: usize| -> f32 {
            let at = at * kind.bytes();
            match kind {
                Kind::Half => half(u16::from_le_bytes([bytes[at], bytes[at + 1]])),
                Kind::Float => {
                    f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
                }
                Kind::Double | Kind::Long => {
                    let mut eight = [0; 8];
                    eight.copy_from_slice(&bytes[at..at + 8]);
                    if kind == Kind::Double {
                        f64::from_le_bytes(eight) as f32
                    } else {
                        i64::from_le_bytes(eight) as f32
                    }
                }
            }
        };
        let mut numbers = Vec::with_capacity(count);
        let mut position = vec![0; shape.len()];
        let mut at = offset;
        for _ in 0..count {
            numbers.push(number(at));
            for axis in (0..shape.len()).rev() {
                position[axis] += 1;
                at += strides[axis];
                if position[axis] < shape[axis] {
                    break;
                }
                at -= strides[axis] * shape[axis];
                position[axis] = 0;
            }
        }
        Ok((shape, numbers))
    }
}

/// A 16-bit floating point number.
fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from(bits >> 10 & 31);
    let fraction = f32::from(bits & 1023);
    sign * match exponent {
        0 => fraction * 2f32.powi(-24),
        31 if fraction == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1024.0 + fraction) * 2f32.powi(exponent - 25),
    }
}

/// Follows a pickle.
struct Reader<'a> {
    rest: &'a [u8],
    stack: Vec<Value>,
    marks: Vec<usize>,
    memo: HashMap<u32, Value>,
    lists: Vec<Vec<Value>>,
    tensors: Vec<Tensor>,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        if count > self.rest.len() {
            bail!("it ends too early");
        }
        let (bytes, rest) = self.rest.split_at(count);
        self.rest = rest;
        Ok(bytes)
    }

    fn number(&mut self, bytes: usize) -> Result<usize> {
        let bytes = self.bytes(bytes)?;
        Ok(bytes
            .iter()
            .rev()
            .fold(0, |number, byte| number << 8 | usize::from(*byte)))
    }

    fn line(&mut self) -> Result<String> {
        let end = self
            .rest
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or_else(|| anyhow!("it ends too early"))?;
        let line = String::from_utf8_lossy(&self.rest[..end]).into_owned();
        self.rest = &self.rest[end + 1..];
        Ok(line)
    }

    fn text(&mut self, length: usize) -> Result<()> {
        let bytes = self.bytes(length)?;
        self.stack
            .push(Value::Text(String::from_utf8_lossy(bytes).into_owned()));
        Ok(())
    }

    fn pop(&mut self) -> Result<Value> {
        self.stack.pop().ok_or_else(|| anyhow!("nothing to take"))
    }

    /// Everything since the last mark.
    fn marked(&mut self) -> Result<Vec<Value>> {
        let mark = self.marks.pop().ok_or_else(|| anyhow!("no mark"))?;
        if mark > self.stack.len() {
            bail!("a misplaced mark");
        }
        Ok(self.stack.split_off(mark))
    }

    fn keep(&mut self, list: Vec<Value>) -> usize {
        self.lists.push(list);
        self.lists.len() - 1
    }

    fn tuple(&mut self, count: usize) -> Result<()> {
        if count > self.stack.len() {
            bail!("nothing to take");
        }
        let items = self.stack.split_off(self.stack.len() - count);
        let list = self.keep(items);
        self.stack.push(Value::List(list));
        Ok(())
    }

    /// Adds to the collection on top of the stack.
    fn add(&mut self, mut items: Vec<Value>) {
        if let Some(Value::List(at) | Value::Dict(at)) = self.stack.last() {
            self.lists[*at].append(&mut items);
        }
    }

    fn remember(&mut self, name: usize) {
        if let Some(value) = self.stack.last() {
            self.memo.insert(name as u32, value.clone());
        }
    }

    fn recall(&mut self, name: usize) -> Result<()> {
        let value = self.memo.get(&(name as u32));
        let value = value.ok_or_else(|| anyhow!("an unknown reference"))?;
        self.stack.push(value.clone());
        Ok(())
    }

    fn run(&mut self) -> Result<Value> {
        loop {
            match self.bytes(1)?[0] {
                0x80 => {
                    self.bytes(1)?; // The version.
                }
                0x95 => {
                    self.bytes(8)?; // Length of what follows.
                }
                b'.' => return self.pop(),
                b'(' => self.marks.push(self.stack.len()),
                b'0' => {
                    self.pop()?;
                }
                b'1' => {
                    self.marked()?;
                }
                b'2' => {
                    let value = self.pop()?;
                    self.stack.extend([value.clone(), value]);
                }
                b'N' | 0x89 => self.stack.push(Value::Other),
                0x88 => self.stack.push(Value::Int(1)),
                b'K' => {
                    let number = self.number(1)?;
                    self.stack.push(Value::Int(number as i64));
                }
                b'M' => {
                    let number = self.number(2)?;
                    self.stack.push(Value::Int(number as i64));
                }
                b'J' => {
                    let number = self.number(4)? as u32 as i32;
                    self.stack.push(Value::Int(i64::from(number)));
                }
                0x8a => {
                    let length = self.number(1)?;
                    let bytes = self.bytes(length)?;
                    self.stack.push(match length {
                        0 => Value::Int(0),
                        1..=8 => {
                            let sign = if bytes[length - 1] & 0x80 == 0 {
                                0
                            } else {
                                255
                            };
                            let mut eight = [sign; 8];
                            eight[..length].copy_from_slice(bytes);
                            Value::Int(i64::from_le_bytes(eight))
                        }
                        _ => Value::Other,
                    });
                }
                b'G' => {
                    self.bytes(8)?;
                    self.stack.push(Value::Other);
                }
                b'X' | b'T' => {
                    let length = self.number(4)?;
                    self.text(length)?;
                }
                0x8c | b'U' => {
                    let length = self.number(1)?;
                    self.text(length)?;
                }
                b'B' => {
                    let length = self.number(4)?;
                    self.bytes(length)?;
                    self.stack.push(Value::Other);
                }
                b'C' => {
                    let length = self.number(1)?;
                    self.bytes(length)?;
                    self.stack.push(Value::Other);
                }
                b'q' => {
                    let name = self.number(1)?;
                    self.remember(name);
                }
                b'r' => {
                    let name = self.number(4)?;
                    self.remember(name);
                }
                0x94 => self.remember(self.memo.len()),
                b'h' => {
                    let name = self.number(1)?;
                    self.recall(name)?;
                }
                b'j' => {
                    let name = self.number(4)?;
                    self.recall(name)?;
                }
                b')' | b']' | 0x8f => self.tuple(0)?,
                0x85 => self.tuple(1)?,
                0x86 => self.tuple(2)?,
                0x87 => self.tuple(3)?,
                b't' | b'l' => {
                    let items = self.marked()?;
                    let list = self.keep(items);
                    self.stack.push(Value::List(list));
                }
                b'}' => {
                    let dict = self.keep(Vec::new());
                    self.stack.push(Value::Dict(dict));
                }
                b'd' => {
                    let items = self.marked()?;
                    let dict = self.keep(items);
                    self.stack.push(Value::Dict(dict));
                }
                b'a' => {
                    let value = self.pop()?;
                    self.add(vec![value]);
                }
                b's' => {
                    let (value, key) = (self.pop()?, self.pop()?);
                    self.add(vec![key, value]);
                }
                b'e' | b'u' | 0x90 => {
                    let items = self.marked()?;
                    self.add(items);
                }
                b'c' => {
                    let (module, name) = (self.line()?, self.line()?);
                    self.stack.push(global(&module, &name));
                }
                0x93 => {
                    let (name, module) = (self.pop()?, self.pop()?);
                    self.stack.push(match (&module, &name) {
                        (Value::Text(module), Value::Text(name)) => global(module, name),
                        _ => Value::Other,
                    });
                }
                b'Q' => {
                    let what = self.pop()?;
                    let storage = self.storage(&what);
                    self.stack.push(storage);
                }
                b'R' | 0x81 => {
                    let (arguments, function) = (self.pop()?, self.pop()?);
                    let value = self.call(&function, &arguments);
                    self.stack.push(value);
                }
                // The rest of an object, which is not needed.
                b'b' => {
                    self.pop()?;
                }
                other => bail!("it contains something unexpected ({other:#x})"),
            }
        }
    }

    /// Where numbers are: ("storage", kind, key, device, count).
    fn storage(&self, what: &Value) -> Value {
        let Value::List(at) = what else {
            return Value::Other;
        };
        match self.lists[*at].as_slice() {
            [_, Value::Global(Global::Storage(kind)), Value::Text(key), ..] => Value::Storage {
                key: key.clone(),
                kind: *kind,
            },
            _ => Value::Other,
        }
    }

    /// What Python would make from a call. Only tensors and dictionaries.
    fn call(&mut self, function: &Value, arguments: &Value) -> Value {
        let Value::List(at) = arguments else {
            return Value::Other;
        };
        match function {
            Value::Global(Global::Dict) => Value::Dict(self.keep(Vec::new())),
            Value::Global(Global::Parameter) => {
                self.lists[*at].first().cloned().unwrap_or(Value::Other)
            }
            Value::Global(Global::Tensor) => match self.tensor(*at) {
                Some(tensor) => {
                    self.tensors.push(tensor);
                    Value::Tensor(self.tensors.len() - 1)
                }
                None => Value::Other,
            },
            _ => Value::Other,
        }
    }

    /// (storage, offset, shape, strides, …)
    fn tensor(&self, arguments: usize) -> Option<Tensor> {
        let [Value::Storage { key, kind }, Value::Int(offset), Value::List(shape), Value::List(strides), ..] =
            self.lists[arguments].as_slice()
        else {
            return None;
        };
        let numbers = |list: usize| -> Option<Vec<usize>> {
            self.lists[list]
                .iter()
                .map(|value| match value {
                    Value::Int(number) => usize::try_from(*number).ok(),
                    _ => None,
                })
                .collect()
        };
        let (shape, strides) = (numbers(*shape)?, numbers(*strides)?);
        (shape.len() == strides.len() && shape.len() <= 8).then_some(Tensor {
            key: key.clone(),
            kind: *kind,
            offset: usize::try_from(*offset).ok()?,
            shape,
            strides,
        })
    }
}

fn global(module: &str, name: &str) -> Value {
    Value::Global(match (module, name) {
        ("collections", "OrderedDict") => Global::Dict,
        ("torch._utils", "_rebuild_tensor_v2" | "_rebuild_tensor") => Global::Tensor,
        ("torch._utils", "_rebuild_parameter") => Global::Parameter,
        ("torch", "HalfStorage") => Global::Storage(Kind::Half),
        ("torch", "FloatStorage") => Global::Storage(Kind::Float),
        ("torch", "DoubleStorage") => Global::Storage(Kind::Double),
        ("torch", "LongStorage") => Global::Storage(Kind::Long),
        _ => return Value::Other,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write as _;

    /// Writes a model file with `description` and one storage.
    pub(crate) fn write(path: &Path, description: &[u8], storage: &[u8]) {
        let mut archive = zip::ZipWriter::new(File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        archive.start_file("model/data.pkl", options).unwrap();
        archive.write_all(description).unwrap();
        archive.start_file("model/data/0", options).unwrap();
        archive.write_all(storage).unwrap();
        archive.finish().unwrap();
    }

    fn temp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("transmogrify-{}-{name}", std::process::id()))
    }

    /// {"w": a 2×3 tensor of halves, stored by columns}
    const TENSOR: &[u8] = b"\x80\x02}X\x01\x00\x00\x00wctorch._utils\n_rebuild_tensor_v2\n\
        ((X\x07\x00\x00\x00storagectorch\nHalfStorage\nX\x01\x00\x00\x000X\x03\x00\x00\x00cpuK\x07tQ\
        K\x01K\x02K\x03\x86K\x01K\x02\x86\x89ccollections\nOrderedDict\n)RtRs.";

    #[test]
    fn tensors_are_read_in_order() {
        let path = temp("tensor.pth");
        // 9, then 1 4 | 2 5 | 3 6 as 16-bit numbers.
        let halves: [u16; 7] = [0x4880, 0x3c00, 0x4400, 0x4000, 0x4500, 0x4200, 0x4600];
        let bytes: Vec<u8> = halves.iter().flat_map(|h| h.to_le_bytes()).collect();
        write(&path, TENSOR, &bytes);
        let mut model = Checkpoint::open(&path).unwrap();
        let root = model.root().clone();
        let tensor = model.tensors(&root)["w"];
        let (shape, numbers) = model.read(tensor).unwrap();
        assert_eq!(shape, [2, 3]);
        assert_eq!(numbers, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        // One that claims more than there is.
        write(&path, TENSOR, &bytes[..8]);
        let mut model = Checkpoint::open(&path).unwrap();
        assert!(model.read(tensor).is_err());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn nothing_in_a_file_is_run() {
        let path = temp("evil.pth");
        let marker = temp("evil-was-here");
        let command = format!("touch {}", marker.display());
        let mut evil = b"\x80\x02cposix\nsystem\nX".to_vec();
        evil.extend((command.len() as u32).to_le_bytes());
        evil.extend(command.as_bytes());
        evil.extend(b"\x85R.");
        write(&path, &evil, &[]);
        assert_eq!(*Checkpoint::open(&path).unwrap().root(), Value::Other);
        assert!(!marker.exists());
        // Damage is an error and never a crash.
        for broken in [
            &b"\x80"[..],
            b"t.",
            b"R.",
            b"h\x09.",
            b"X\xff\xff\xff\xff.",
            b"\x87.",
        ] {
            write(&path, broken, &[]);
            assert!(Checkpoint::open(&path).is_err());
        }
        let deep = [b"]".repeat(200_000), b"a".repeat(199_999), b".".to_vec()].concat();
        write(&path, &deep, &[]);
        assert!(Checkpoint::open(&path).is_ok());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn halves() {
        for (bits, number) in [
            (0x0000, 0.0),
            (0x3c00, 1.0),
            (0xc000, -2.0),
            (0x3555, 0.333_251_95),
            (0x7bff, 65504.0),
            (0x0001, 5.960_464_5e-8),
        ] {
            assert_eq!(half(bits), number);
        }
        assert!(half(0x7e00).is_nan());
    }
}
