//! HarfBuzz as Chromium ships it, with a meter on its operation budget.

use std::ffi::{c_char, c_int, c_void};

/// What the budget grows by for each character in the line.
pub const OPERATIONS_PER_CHARACTER: i32 = 4096;
/// The budget of a line with few characters.
pub const MINIMUM_OPERATIONS: i32 = 65536;
/// More than any program needs, but it fits in 32 bits.
const UNLIMITED: usize = 1_000_000_000;
const MAX_LOOKUPS: usize = 8192;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Glyph {
    pub id: u32,
    pub cluster: u32,
    pub x_offset: i32,
    pub y_offset: i32,
    pub x_advance: i32,
}

unsafe extern "C" {
    fn fm_font(data: *const c_char, size: u32) -> *mut c_void;
    fn fm_font_destroy(font: *mut c_void);
    fn fm_shape(font: *mut c_void, text: *const c_char, size: u32, factor: c_int, used: *mut c_int) -> *mut c_void;
    fn fm_length(buffer: *mut c_void) -> u32;
    fn fm_glyphs(buffer: *mut c_void, out: *mut Glyph);
    fn fm_buffer_destroy(buffer: *mut c_void);
    fn fm_costs(self_costs: *mut c_int, calls: *mut c_int);
}

pub enum Budget {
    /// What a browser gives a line of this length.
    Browser,
    Unlimited,
}

pub struct Shaped {
    pub glyphs: Vec<Glyph>,
    pub operations: i32,
}

/// What one lookup cost in the last line that was shaped on this thread.
#[derive(Clone, Copy, Debug)]
pub struct Cost {
    pub lookup: usize,
    pub calls: i32,
    /// Without the lookups it calls.
    pub operations: i32,
}

pub struct Font(*mut c_void);

// SAFETY: HarfBuzz fonts can be shared between threads as long as nothing changes them, and nothing here does.
unsafe impl Send for Font {}
unsafe impl Sync for Font {}

impl Font {
    pub fn new(data: &[u8]) -> Self {
        // SAFETY: HarfBuzz copies the data before this returns.
        Self(unsafe { fm_font(data.as_ptr().cast(), data.len() as u32) })
    }

    pub fn shape(&self, text: &str, budget: Budget) -> Shaped {
        let factor = match budget {
            Budget::Browser => OPERATIONS_PER_CHARACTER,
            Budget::Unlimited => (UNLIMITED / text.chars().count().max(1)) as i32,
        };
        let mut operations = 0;

        // SAFETY: the text outlives the call, and the buffer is read into a vector of its own length before it goes.
        let glyphs = unsafe {
            let buffer = fm_shape(self.0, text.as_ptr().cast(), text.len() as u32, factor, &mut operations);
            let mut glyphs = vec![Glyph::default(); fm_length(buffer) as usize];
            fm_glyphs(buffer, glyphs.as_mut_ptr());
            fm_buffer_destroy(buffer);
            glyphs
        };

        Shaped { glyphs, operations }
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        // SAFETY: this is the only owner.
        unsafe { fm_font_destroy(self.0) }
    }
}

/// The cost of every lookup that ran in the last line shaped on this thread.
pub fn costs() -> Vec<Cost> {
    let mut operations = vec![0; MAX_LOOKUPS];
    let mut calls = vec![0; MAX_LOOKUPS];

    // SAFETY: both have room for every counter.
    unsafe { fm_costs(operations.as_mut_ptr(), calls.as_mut_ptr()) };

    (0..MAX_LOOKUPS)
        .filter(|&lookup| calls[lookup] > 0)
        .map(|lookup| Cost {
            lookup,
            calls: calls[lookup],
            operations: operations[lookup],
        })
        .collect()
}

/// How many operations a browser gives a line with this many characters.
pub fn budget(characters: usize) -> i32 {
    (characters as i32 * OPERATIONS_PER_CHARACTER).max(MINIMUM_OPERATIONS)
}

/// How many characters a line needs for this many operations.
pub fn line_length(operations: i32) -> i32 {
    if operations <= MINIMUM_OPERATIONS {
        return 1;
    }

    (operations + OPERATIONS_PER_CHARACTER - 1) / OPERATIONS_PER_CHARACTER
}
