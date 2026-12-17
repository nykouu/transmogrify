//! Examples of how a voice sounds, which come with some RVC voices.
//!
//! The `.index` file is made by FAISS: examples sorted into groups, each
//! around a centre.

use std::fs::File;
use std::io::{BufReader, Read, Seek as _, SeekFrom};
use std::path::Path;

use anyhow::{bail, Context as _, Result};

/// Larger ones would take gigabytes.
const MAX_EXAMPLES: usize = 1_000_000;
/// Groups to look into, and examples to use.
const GROUPS: usize = 4;
const NEAREST: usize = 8;

pub struct Index {
    size: usize,
    centres: Vec<f32>,
    examples: Vec<f32>,
    /// Where each group begins; one more than there are groups.
    starts: Vec<usize>,
}

fn number(input: &mut impl Read) -> Result<u64> {
    let mut bytes = [0; 8];
    input.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn name(input: &mut impl Read) -> Result<[u8; 4]> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Every part begins with the size of a vector, their number, and details.
fn header(input: &mut impl Read) -> Result<(usize, usize)> {
    let size = u32::from_le_bytes(name(input)?) as usize;
    let count = number(input)? as usize;
    let mut rest = [0; 17];
    input.read_exact(&mut rest)?;
    if u32::from_le_bytes(name(input)?) > 1 {
        name(input)?;
    }
    if count > MAX_EXAMPLES {
        bail!("it has too many examples");
    }
    Ok((size, count))
}

fn vectors(input: &mut impl Read, numbers: usize) -> Result<Vec<f32>> {
    let mut bytes = Vec::new();
    input.take(numbers as u64 * 4).read_to_end(&mut bytes)?;
    if bytes.len() != numbers * 4 {
        bail!("it ends too early");
    }
    let (numbers, _) = bytes.as_chunks::<4>();
    Ok(numbers.iter().map(|b| f32::from_le_bytes(*b)).collect())
}

fn distance(a: &[f32], b: &[f32]) -> f32 {
    // In groups of eight, which the compiler turns into vector code.
    let ((a, a_rest), (b, b_rest)) = (a.as_chunks::<8>(), b.as_chunks::<8>());
    let mut sums = [0f32; 8];
    for (a, b) in a.iter().zip(b) {
        for i in 0..8 {
            sums[i] += (a[i] - b[i]) * (a[i] - b[i]);
        }
    }
    let rest: f32 = a_rest
        .iter()
        .zip(b_rest)
        .map(|(a, b)| (a - b).powi(2))
        .sum();
    sums.iter().sum::<f32>() + rest
}

/// The closest few of `vectors`: distance and position.
fn closest<'a>(
    to: &[f32],
    vectors: impl Iterator<Item = (usize, &'a [f32])>,
    count: usize,
) -> Vec<(f32, usize)> {
    let mut best: Vec<(f32, usize)> = Vec::with_capacity(count + 1);
    for (position, vector) in vectors {
        let distance = distance(to, vector);
        if best.len() < count || distance < best[best.len() - 1].0 {
            let at = best.partition_point(|(known, _)| *known <= distance);
            best.insert(at, (distance, position));
            best.truncate(count);
        }
    }
    best
}

impl Index {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        Self::read(&mut BufReader::new(file)).context("this index cannot be used")
    }

    fn read(input: &mut BufReader<File>) -> Result<Self> {
        if &name(input)? != b"IwFl" {
            bail!("it is of another kind");
        }
        let (size, count) = header(input)?;
        if ![256, 768].contains(&size) {
            bail!("it does not belong to an RVC voice");
        }
        if count == 0 {
            bail!("it is empty (the file that starts with “added” is the right one)");
        }
        let groups = number(input)? as usize;
        number(input)?;
        if !matches!(&name(input)?, b"IxF2" | b"IxFI" | b"IxFl") {
            bail!("it is of another kind");
        }
        let (width, centres) = header(input)?;
        if width != size || centres != groups || number(input)? as usize != groups * size {
            bail!("its groups are damaged");
        }
        let centres = vectors(input, groups * size)?;
        // A table of positions that may be there.
        let mut kind = [0];
        input.read_exact(&mut kind)?;
        for bytes in [8, 16].iter().take(if kind[0] == 2 { 2 } else { 1 }) {
            let length = number(input)?;
            input.seek(SeekFrom::Current(
                i64::try_from(length.saturating_mul(*bytes)).unwrap_or(i64::MAX / 2),
            ))?;
        }
        if &name(input)? != b"ilar"
            || number(input)? as usize != groups
            || number(input)? as usize != size * 4
        {
            bail!("it is of another kind");
        }
        let mut lengths = vec![0usize; groups];
        match &name(input)? {
            b"full" => {
                if number(input)? as usize != groups {
                    bail!("its groups are damaged");
                }
                for length in &mut lengths {
                    *length = number(input)? as usize;
                }
            }
            b"sprs" => {
                for _ in 0..number(input)? / 2 {
                    let (group, length) = (number(input)? as usize, number(input)? as usize);
                    match lengths.get_mut(group) {
                        Some(known) => *known = length,
                        None => bail!("its groups are damaged"),
                    }
                }
            }
            _ => bail!("it is of another kind"),
        }
        let total = lengths
            .iter()
            .try_fold(0usize, |all, n| all.checked_add(*n));
        if total != Some(count) {
            bail!("its groups are damaged");
        }
        let mut examples = Vec::with_capacity(count * size);
        let mut starts = vec![0];
        for length in lengths.into_iter() {
            if length > 0 {
                examples.extend(vectors(input, length * size)?);
                // Their numbers.
                input.seek(SeekFrom::Current(length as i64 * 8))?;
            }
            starts.push(examples.len() / size);
        }
        Ok(Self {
            size,
            centres,
            examples,
            starts,
        })
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// What the voice itself sounded like when it said much the same.
    pub fn nearest(&self, features: &[f32]) -> Vec<f32> {
        let centres = self.centres.chunks_exact(self.size).enumerate();
        let groups = closest(features, centres, GROUPS);
        let examples = groups.iter().flat_map(|(_, group)| {
            (self.starts[*group]..self.starts[group + 1])
                .map(|at| (at, &self.examples[at * self.size..(at + 1) * self.size]))
        });
        let best = closest(features, examples, NEAREST);
        if best.is_empty() {
            return features.to_vec();
        }
        let weight = |distance: f32| distance.max(1e-3).powi(-2);
        let total: f32 = best.iter().map(|(distance, _)| weight(*distance)).sum();
        let mut mix = vec![0.0; self.size];
        for (distance, at) in best {
            let share = weight(distance) / total;
            let example = &self.examples[at * self.size..(at + 1) * self.size];
            for (mix, value) in mix.iter_mut().zip(example) {
                *mix += value * share;
            }
        }
        mix
    }
}
