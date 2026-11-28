mod admission;
#[cfg(feature = "test-support")]
#[allow(missing_docs)]
pub(crate) mod measurement;
mod packed;
mod scan;
mod spelling;
mod storage;

use zeroize::Zeroizing;

use packed::{Entry, Part, Root};
use spelling::{Anchor, Lane};
use storage::{Heads, Pages, pages};

pub(crate) use scan::{HistoryMatch, Selection, Selector, View};

const SOURCE_BYTES: [usize; 4] = [262_144, 1_048_576, 131_072, 174_764];
const SOURCE_VALUES: [usize; 4] = [256, 1024, 256, 1];
const MAX_BYTES: usize = SOURCE_BYTES[0] + SOURCE_BYTES[1] + SOURCE_BYTES[2] + SOURCE_BYTES[3];
pub(in crate::wire::product) const MAX_ROOTS: usize =
    SOURCE_VALUES[0] + SOURCE_VALUES[1] + SOURCE_VALUES[2] + SOURCE_VALUES[3];
const MAX_PARTS: usize = SOURCE_VALUES[0]
    + SOURCE_VALUES[2]
    + (SOURCE_BYTES[0] + SOURCE_BYTES[2] + SOURCE_VALUES[0] + SOURCE_VALUES[2]) / 9
    + 2 * SOURCE_VALUES[1]
    + SOURCE_VALUES[3];
const MAX_ENTRIES: usize = 5 * MAX_PARTS + 2 * MAX_ROOTS;
const MAX_BOUND: usize = 5_066_752;
const BYTE_PAGES: usize = pages(MAX_BYTES);
const ROOT_PAGES: usize = pages(MAX_ROOTS * Root::SIZE);
const PART_PAGES: usize = pages(MAX_PARTS * Part::SIZE);
const ENTRY_PAGES: usize = pages(MAX_ENTRIES * Entry::SIZE);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AdmissionError {
    Seed,
    Allocation,
    Limit,
    InvalidAlias,
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Source {
    Raw,
    Wire,
    Local,
    Derived,
}

impl Source {
    const ALL: [Self; 4] = [Self::Raw, Self::Wire, Self::Local, Self::Derived];

    fn mask(self) -> u8 {
        1 << self as u8
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Candidate<'a> {
    value: &'a str,
    source: Source,
}

impl<'a> Candidate<'a> {
    pub(crate) fn new(value: &'a str, source: Source) -> Self {
        Self { value, source }
    }
}

#[derive(Clone, Copy, Default)]
struct Layout {
    bytes: usize,
    roots: usize,
    parts: usize,
    entries: usize,
    source_bytes: [usize; 4],
    source_values: [usize; 4],
}

impl Layout {
    fn bound(self) -> usize {
        use storage::{HEAD_PAGES, PAGE_SIZE};
        let stored = pages(self.source_bytes.iter().sum())
            + pages(self.parts * Part::SIZE)
            + pages(self.entries * Entry::SIZE)
            + HEAD_PAGES.min(self.entries)
            + pages(self.source_values.iter().sum::<usize>() * Root::SIZE)
            + pages(self.source_values.iter().sum::<usize>() * admission::RECORD_SIZE);
        stored * PAGE_SIZE + 12_288 + 4096
    }
}

struct Hash(Zeroizing<[[u128; 2]; 18]>);

impl Hash {
    fn new(
        fill: impl FnOnce(&mut [u8]) -> Result<(), AdmissionError>,
    ) -> Result<Self, AdmissionError> {
        let mut bytes = Zeroizing::new([0; 18 * 2 * 16]);
        fill(&mut bytes[..])?;
        let mut salts = Zeroizing::new([[0u128; 2]; 18]);
        let (words, _) = bytes.as_chunks::<16>();
        for (salt, word) in salts.iter_mut().flatten().zip(words) {
            *salt = u128::from_le_bytes(*word);
        }
        Ok(Self(salts))
    }

    fn location(&self, lane: Lane, anchor: &Anchor) -> (usize, u32) {
        let domain = match lane {
            Lane::Folded => 0,
            Lane::Base64 => 8,
            Lane::Unicode => 16,
        } + anchor.width
            - 1;
        let [multiplier, addend] = &self.0[domain];
        let hash = (multiplier
            .wrapping_mul(u128::from(*anchor.packed))
            .wrapping_add(*addend)
            >> 84) as u64;
        ((hash >> 26) as usize, (hash & ((1 << 26) - 1)) as u32)
    }
}

pub(crate) struct Index {
    bytes: Pages<BYTE_PAGES>,
    roots: Pages<ROOT_PAGES>,
    parts: Pages<PART_PAGES>,
    entries: Pages<ENTRY_PAGES>,
    heads: Heads,
    masks: Zeroizing<[[u8; 256]; 2]>,
    scalar_widths: Zeroizing<u8>,
    hash: Hash,
    layout: Layout,
}

impl Index {
    pub(crate) fn new() -> Result<Self, AdmissionError> {
        Self::with_entropy(|bytes| getrandom::fill(bytes).map_err(|_| AdmissionError::Seed))
    }

    pub(crate) fn with_entropy(
        fill: impl FnOnce(&mut [u8]) -> Result<(), AdmissionError>,
    ) -> Result<Self, AdmissionError> {
        let hash = Hash::new(fill)?;
        Ok(Self {
            bytes: Pages::new()?,
            roots: Pages::new()?,
            parts: Pages::new()?,
            entries: Pages::new()?,
            heads: Heads::new()?,
            masks: Zeroizing::new([[0; 256]; 2]),
            scalar_widths: Zeroizing::new(0),
            hash,
            layout: Layout::default(),
        })
    }

    pub(crate) fn bound(&self) -> usize {
        self.layout.bound()
    }

    pub(crate) fn admission_count(&self) -> usize {
        self.layout.source_values.iter().sum()
    }

    pub(in crate::wire::product) fn root_len(&self, id: usize) -> Option<usize> {
        (id < self.layout.roots).then(|| self.root(id).len())
    }

    pub(in crate::wire::product) fn copy_root(&self, id: usize, out: &mut [u8]) -> Option<()> {
        if id >= self.layout.roots {
            return None;
        }
        let root = self.root(id);
        if root.len() != out.len() {
            return None;
        }
        self.bytes.read_into(root.offset(), out);
        Some(())
    }

    pub(crate) fn root_is(&self, id: usize, input: &[u8], folded: bool) -> bool {
        if id >= self.layout.roots {
            return false;
        }
        let root = self.root(id);
        root.len() == input.len() && self.bytes.equal(root.offset(), input, folded)
    }

    pub(in crate::wire::product) fn record_screening_roles(
        &mut self,
        id: usize,
        roles: u8,
    ) -> bool {
        let mut root = self.root(id);
        if !root.add_screening_roles(roles) {
            return false;
        }
        self.roots.write(id * Root::SIZE, &root.0[..]);
        true
    }

    pub(in crate::wire::product) fn has_screening_roles(&self, id: usize, roles: u8) -> bool {
        self.root(id).screening_roles() & roles == roles
    }

    fn root(&self, id: usize) -> Root {
        Root(self.roots.read(id * Root::SIZE))
    }

    fn part(&self, id: usize) -> Part {
        Part::from_bytes(self.parts.read(id * Part::SIZE))
    }

    fn entry(&self, id: u32) -> Entry {
        Entry::from_bytes(self.entries.read((id as usize - 1) * Entry::SIZE))
    }
}
