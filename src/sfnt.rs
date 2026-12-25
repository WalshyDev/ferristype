//! Puts tables together into a font file.

use std::collections::BTreeMap;

use crate::bytes::Put;
use crate::set::Glyph;

fn checksum(bytes: &[u8]) -> u32 {
    bytes
        .chunks(4)
        .map(|chunk| {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            u32::from_be_bytes(word)
        })
        .fold(0, u32::wrapping_add)
}

pub fn font(tables: &BTreeMap<[u8; 4], Vec<u8>>) -> Vec<u8> {
    let count = tables.len() as u16;
    let power = count.ilog2() as u16;
    let mut bytes = Vec::new();
    bytes
        .u32(0x0001_0000)
        .u16(count)
        .u16(16 << power)
        .u16(power)
        .u16(16 * (count - (1 << power)));

    let mut at = 12 + 16 * tables.len();
    for (tag, data) in tables {
        bytes.extend(tag);
        bytes.u32(checksum(data)).u32(at as u32).u32(data.len() as u32);
        at += data.len().next_multiple_of(4);
    }
    for data in tables.values() {
        bytes.extend(data);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
    }

    // the head table holds a checksum of the whole file
    if let Some(entry) = bytes[12..]
        .chunks(16)
        .take(tables.len())
        .position(|entry| entry.starts_with(b"head"))
    {
        let entry = 12 + 16 * entry;
        let head = u32::from_be_bytes(bytes[entry + 8..entry + 12].try_into().expect("four bytes")) as usize;
        let adjustment = 0xB1B0_AFBAu32.wrapping_sub(checksum(&bytes));
        bytes[head + 8..head + 12].copy_from_slice(&adjustment.to_be_bytes());
    }

    bytes
}

/// Which glyph each character starts as.
pub fn cmap(characters: &BTreeMap<u32, Glyph>) -> Vec<u8> {
    let mut groups: Vec<(u32, u32, u32)> = Vec::new();
    for (&character, &glyph) in characters {
        match groups.last_mut() {
            Some((first, last, start))
                if *last + 1 == character && *start + (character - *first) == u32::from(glyph) =>
            {
                *last = character;
            }
            _ => groups.push((character, character, u32::from(glyph))),
        }
    }

    let mut subtable = Vec::new();
    subtable
        .u16(12)
        .u16(0)
        .u32(16 + 12 * groups.len() as u32)
        .u32(0)
        .u32(groups.len() as u32);
    for (first, last, glyph) in groups {
        subtable.u32(first).u32(last).u32(glyph);
    }

    let mut bytes = Vec::new();
    bytes.u16(0).u16(2);
    for (platform, encoding) in [(0, 4), (3, 10)] {
        bytes.u16(platform).u16(encoding).u32(4 + 8 * 2);
    }
    bytes.extend(subtable);
    bytes
}

/// A table of names for the font itself, in English and for every platform that reads them.
pub fn name(names: &[(u16, &str)]) -> Vec<u8> {
    let mut storage = Vec::new();
    let mut bytes = Vec::new();
    bytes.u16(0).u16(names.len() as u16).u16(6 + 12 * names.len() as u16);
    for (id, text) in names {
        let start = storage.len();
        storage.u16s(text.encode_utf16());
        bytes
            .u16(3)
            .u16(1)
            .u16(0x409)
            .u16(*id)
            .u16((storage.len() - start) as u16)
            .u16(start as u16);
    }
    bytes.extend(storage);
    bytes
}
