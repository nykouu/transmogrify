//! Talks to the processes that voices run in: numbers are little-endian, text
//! and sound come after their length.

use std::io::{self, Read, Write};

use anyhow::{bail, Result};

/// Nothing sent is nearly this long; larger lengths are garbage.
const MAX_LENGTH: usize = 64 * 1024 * 1024;

pub fn put_number(out: &mut impl Write, number: u32) -> io::Result<()> {
    out.write_all(&number.to_le_bytes())
}

pub fn put_text(out: &mut impl Write, text: &str) -> io::Result<()> {
    put_number(out, text.len() as u32)?;
    out.write_all(text.as_bytes())
}

pub fn put_sound(out: &mut impl Write, samples: &[f32]) -> io::Result<()> {
    put_number(out, samples.len() as u32)?;
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    out.write_all(&bytes)
}

pub fn get_number(input: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn get_bytes(input: &mut impl Read, unit: usize) -> io::Result<Vec<u8>> {
    let length = get_number(input)? as usize * unit;
    if length > MAX_LENGTH {
        return Err(io::Error::other("impossible length"));
    }
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub fn get_text(input: &mut impl Read) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&get_bytes(input, 1)?).into_owned())
}

pub fn get_sound(input: &mut impl Read) -> io::Result<Vec<f32>> {
    let bytes = get_bytes(input, 4)?;
    let (samples, _) = bytes.as_chunks::<4>();
    Ok(samples.iter().map(|b| f32::from_le_bytes(*b)).collect())
}

/// The pipe to the app, after making prints go to the error output.
pub fn take_stdout() -> Result<std::fs::File> {
    use std::os::fd::FromRawFd as _;
    // SAFETY: duplicates and replaces descriptors this process owns.
    unsafe {
        let pipe = libc::dup(1);
        if pipe < 0 || libc::dup2(2, 1) < 0 {
            bail!("no output: {}", io::Error::last_os_error());
        }
        Ok(std::fs::File::from_raw_fd(pipe))
    }
}
