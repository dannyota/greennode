use zeroize::{Zeroize, Zeroizing};

use super::AdmissionError;

pub(super) const PAGE_SIZE: usize = 4096;
pub(super) const HEAD_COUNT: usize = 1 << 18;
pub(super) const HEADS_PER_PAGE: usize = PAGE_SIZE / size_of::<u32>();
pub(super) const HEAD_PAGES: usize = HEAD_COUNT / HEADS_PER_PAGE;

pub(super) const fn pages(bytes: usize) -> usize {
    bytes.div_ceil(PAGE_SIZE)
}

struct Page(Box<[u8; PAGE_SIZE]>);

impl Drop for Page {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

fn page() -> Result<Page, AdmissionError> {
    let mut storage = Vec::new();
    storage
        .try_reserve_exact(PAGE_SIZE)
        .map_err(|_| AdmissionError::Allocation)?;
    storage.resize(PAGE_SIZE, 0);
    storage
        .into_boxed_slice()
        .try_into()
        .map(Page)
        .map_err(|_| AdmissionError::Allocation)
}

pub(super) struct Pages<const LIMIT: usize> {
    pages: Vec<Page>,
}

impl<const LIMIT: usize> Pages<LIMIT> {
    pub(super) fn new() -> Result<Self, AdmissionError> {
        let mut pages = Vec::new();
        pages
            .try_reserve_exact(LIMIT)
            .map_err(|_| AdmissionError::Allocation)?;
        Ok(Self { pages })
    }

    pub(super) fn reserve(&mut self, bytes: usize) -> Result<(), AdmissionError> {
        let requested = pages(bytes);
        if requested > LIMIT {
            return Err(AdmissionError::Limit);
        }
        while self.pages.len() < requested {
            self.pages.push(page()?);
        }
        Ok(())
    }

    pub(super) fn truncate(&mut self, previous: usize) {
        self.pages.truncate(previous);
    }

    pub(super) fn write(&mut self, mut offset: usize, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let start = offset % PAGE_SIZE;
            let count = bytes.len().min(PAGE_SIZE - start);
            self.pages[offset / PAGE_SIZE].0[start..start + count].copy_from_slice(&bytes[..count]);
            offset += count;
            bytes = &bytes[count..];
        }
    }

    pub(super) fn read<const N: usize>(&self, offset: usize) -> Zeroizing<[u8; N]> {
        let mut buffer = Zeroizing::new([0; N]);
        self.read_into(offset, &mut buffer[..]);
        buffer
    }

    pub(super) fn read_into(&self, mut offset: usize, mut buffer: &mut [u8]) {
        while !buffer.is_empty() {
            let start = offset % PAGE_SIZE;
            let count = buffer.len().min(PAGE_SIZE - start);
            buffer[..count]
                .copy_from_slice(&self.pages[offset / PAGE_SIZE].0[start..start + count]);
            offset += count;
            buffer = &mut buffer[count..];
        }
    }

    pub(super) fn byte(&self, offset: usize) -> u8 {
        self.pages[offset / PAGE_SIZE].0[offset % PAGE_SIZE]
    }

    pub(super) fn equals(&self, offset: usize, bytes: &[u8]) -> bool {
        self.equal(offset, bytes, false)
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "sdk-matcher.md specifies ASCII-folded credential byte matching"
    )]
    pub(super) fn equal(&self, mut offset: usize, mut bytes: &[u8], folded: bool) -> bool {
        while !bytes.is_empty() {
            let start = offset % PAGE_SIZE;
            let count = bytes.len().min(PAGE_SIZE - start);
            let stored = &self.pages[offset / PAGE_SIZE].0[start..start + count];
            let value = &bytes[..count];
            if !(if folded {
                stored.eq_ignore_ascii_case(value)
            } else {
                stored == value
            }) {
                return false;
            }
            offset += count;
            bytes = &bytes[count..];
        }
        true
    }
}

pub(super) struct Heads {
    pages: Vec<Option<Page>>,
}

impl Heads {
    pub(super) fn new() -> Result<Self, AdmissionError> {
        let mut pages = Vec::new();
        pages
            .try_reserve_exact(HEAD_PAGES)
            .map_err(|_| AdmissionError::Allocation)?;
        pages.resize_with(HEAD_PAGES, || None);
        Ok(Self { pages })
    }

    pub(super) fn reserve(&mut self, needed: &HeadSet) -> Result<HeadSet, AdmissionError> {
        let mut added = HeadSet::default();
        for number in needed.members() {
            if self.pages[number].is_some() {
                continue;
            }
            match page() {
                Ok(page) => {
                    self.pages[number] = Some(page);
                    added.insert(number);
                }
                Err(error) => {
                    self.rollback(&added);
                    return Err(error);
                }
            }
        }
        Ok(added)
    }

    pub(super) fn rollback(&mut self, added: &HeadSet) {
        for number in added.members() {
            self.pages[number] = None;
        }
    }

    pub(super) fn get(&self, bucket: usize) -> u32 {
        let offset = (bucket % HEADS_PER_PAGE) * size_of::<u32>();
        self.pages[bucket / HEADS_PER_PAGE]
            .as_ref()
            .map_or(0, |page| {
                let mut bytes = Zeroizing::new([0; size_of::<u32>()]);
                bytes.copy_from_slice(&page.0[offset..offset + size_of::<u32>()]);
                u32::from_le_bytes(*bytes)
            })
    }

    pub(super) fn set(&mut self, bucket: usize, head: u32) {
        let offset = (bucket % HEADS_PER_PAGE) * size_of::<u32>();
        let page = self.pages[bucket / HEADS_PER_PAGE].as_mut().unwrap();
        page.0[offset..offset + size_of::<u32>()]
            .copy_from_slice(&Zeroizing::new(head.to_le_bytes())[..]);
    }
}

#[derive(Default)]
pub(super) struct HeadSet(Zeroizing<[u64; HEAD_PAGES / 64]>);

impl HeadSet {
    pub(super) fn insert(&mut self, page: usize) {
        self.0[page / 64] |= 1 << (page % 64);
    }

    fn members(&self) -> impl Iterator<Item = usize> + '_ {
        self.0
            .iter()
            .copied()
            .enumerate()
            .flat_map(|(word, mut bits)| {
                std::iter::from_fn(move || {
                    if bits == 0 {
                        return None;
                    }
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    Some(word * 64 + bit)
                })
            })
    }
}
