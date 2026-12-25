//! Big-endian writing, and tables with 16-bit offsets to child tables.

use std::collections::HashMap;

/// An offset that does not fit in 16 bits.
#[derive(Debug)]
pub struct TooFar;

pub trait Put {
    fn u16(&mut self, value: u16) -> &mut Self;
    fn i16(&mut self, value: i16) -> &mut Self;
    fn u32(&mut self, value: u32) -> &mut Self;
    fn u16s(&mut self, values: impl IntoIterator<Item = u16>) -> &mut Self;
}

impl Put for Vec<u8> {
    fn u16(&mut self, value: u16) -> &mut Self {
        self.extend(value.to_be_bytes());
        self
    }

    fn i16(&mut self, value: i16) -> &mut Self {
        self.extend(value.to_be_bytes());
        self
    }

    fn u32(&mut self, value: u32) -> &mut Self {
        self.extend(value.to_be_bytes());
        self
    }

    fn u16s(&mut self, values: impl IntoIterator<Item = u16>) -> &mut Self {
        for value in values {
            self.u16(value);
        }
        self
    }
}

/// A table whose 16-bit offsets point at child tables placed after it. Identical children are stored once.
#[derive(Default)]
pub struct Table {
    pub bytes: Vec<u8>,
    children: Vec<(usize, Vec<u8>)>,
    last: Vec<(usize, Vec<u8>)>,
}

impl Table {
    pub fn offset(&mut self, child: Vec<u8>) -> &mut Self {
        self.children.push((self.bytes.len(), child));
        self.bytes.u16(0);
        self
    }

    /// A child that goes after all the others. That is for lists of glyphs, so that tables which do the same for other
    /// glyphs have the same offsets, which compresses well. These can also be too long for anything after them.
    pub fn offset_last(&mut self, child: Vec<u8>) -> &mut Self {
        self.last.push((self.bytes.len(), child));
        self.bytes.u16(0);
        self
    }

    pub fn finish(mut self) -> Result<Vec<u8>, TooFar> {
        self.last.sort_by_key(|(_, child)| child.len());
        let mut placed: HashMap<Vec<u8>, u16> = HashMap::new();

        for (position, child) in self.children.into_iter().chain(self.last) {
            let at = match placed.get(&child) {
                Some(&at) => at,
                None => {
                    let at = u16::try_from(self.bytes.len()).map_err(|_| TooFar)?;
                    self.bytes.extend(&child);
                    placed.insert(child, at);
                    at
                }
            };
            self.bytes[position..position + 2].copy_from_slice(&at.to_be_bytes());
        }

        Ok(self.bytes)
    }
}
