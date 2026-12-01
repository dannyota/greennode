use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{
    AdmissionError, Candidate, Index, Layout, MAX_BOUND, MAX_BYTES, MAX_ENTRIES, MAX_PARTS,
    MAX_ROOTS, SOURCE_BYTES, SOURCE_VALUES, Source,
    packed::{Entry, Part, Root},
    spelling::{self, Lane},
    storage::{HEADS_PER_PAGE, HeadSet, Pages, pages},
};

pub(super) const RECORD_SIZE: usize = 32;
const STAGING_PAGES: usize = pages(MAX_ROOTS * RECORD_SIZE);
const DIGEST_PREFIX: usize = 24;

impl Index {
    pub(in crate::wire::product) fn empty_setup_work() -> usize {
        Layout::default().bound()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn append(&mut self, candidates: &[Candidate<'_>]) -> Result<(), AdmissionError> {
        self.append_iter(candidates.iter().copied())
    }

    pub(crate) fn append_iter<'a>(
        &mut self,
        candidates: impl Iterator<Item = Candidate<'a>> + Clone,
    ) -> Result<(), AdmissionError> {
        self.reserve_and_publish(candidates, || Ok(()))
    }

    #[cfg(test)]
    pub(crate) fn append_before_publish(
        &mut self,
        candidates: &[Candidate<'_>],
        before_publish: impl FnOnce() -> Result<(), AdmissionError>,
    ) -> Result<(), AdmissionError> {
        self.reserve_and_publish(candidates.iter().copied(), before_publish)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn append_iter_before_publish<'a>(
        &mut self,
        candidates: impl Iterator<Item = Candidate<'a>> + Clone,
        before_publish: impl FnOnce() -> Result<(), AdmissionError>,
    ) -> Result<(), AdmissionError> {
        self.reserve_and_publish(candidates, before_publish)
    }

    fn reserve_and_publish<'a>(
        &mut self,
        candidates: impl Iterator<Item = Candidate<'a>> + Clone,
        before_publish: impl FnOnce() -> Result<(), AdmissionError>,
    ) -> Result<(), AdmissionError> {
        let plan = Plan::new(self, candidates.clone())?;
        let old = self.layout;
        let reserved = self.reserve(&plan);
        let result = reserved
            .and_then(|heads| before_publish().inspect_err(|_| self.heads.rollback(&heads)));
        if let Err(error) = result {
            self.bytes.truncate(pages(old.bytes));
            self.roots.truncate(pages(old.roots * Root::SIZE));
            self.parts.truncate(pages(old.parts * Part::SIZE));
            self.entries.truncate(pages(old.entries * Entry::SIZE));
            return Err(error);
        }
        self.publish(&plan, candidates);
        Ok(())
    }

    pub(crate) fn root_id(&self, value: &str) -> Option<usize> {
        self.find_root(value, &digest(value)).map(|(id, _)| id)
    }

    pub(in crate::wire::product) fn root_id_with_work(
        &self,
        value: &str,
        work: &mut usize,
    ) -> Option<Option<usize>> {
        *work = work.checked_sub(value.len())?;
        let digest = digest(value);
        for id in 0..self.layout.roots {
            *work = work.checked_sub(1)?;
            let root = self.root(id);
            if root.len() == value.len() && root.digest_is(&digest) {
                *work = work.checked_sub(value.len())?;
                if self.bytes.equals(root.offset(), value.as_bytes()) {
                    return Some(Some(id));
                }
            }
        }
        Some(None)
    }

    fn find_root(&self, value: &str, digest: &[u8; 32]) -> Option<(usize, u8)> {
        (0..self.layout.roots).find_map(|id| {
            let root = self.root(id);
            (root.len() == value.len()
                && root.digest_is(digest)
                && self.bytes.equals(root.offset(), value.as_bytes()))
            .then_some((id, root.roles()))
        })
    }

    fn reserve(&mut self, plan: &Plan) -> Result<HeadSet, AdmissionError> {
        let layout = plan.layout;
        self.bytes.reserve(layout.bytes)?;
        self.roots.reserve(layout.roots * Root::SIZE)?;
        self.parts.reserve(layout.parts * Part::SIZE)?;
        self.entries.reserve(layout.entries * Entry::SIZE)?;
        self.heads.reserve(&plan.heads)
    }

    fn publish<'a>(
        &mut self,
        plan: &Plan,
        candidates: impl Iterator<Item = Candidate<'a>> + Clone,
    ) {
        let mut offset = self.layout.bytes;
        let mut part_id = self.layout.parts;
        let mut entry_id = self.layout.entries;
        for record in plan.records() {
            let id = record.root();
            let root_pos = id * Root::SIZE;
            if id < self.layout.roots {
                let mut root = self.root(id);
                root.add_roles(record.roles());
                self.roots.write(root_pos, &root.0[..]);
                continue;
            }
            let Some(value) = candidates
                .clone()
                .nth(record.candidate())
                .map(|candidate| candidate.value)
            else {
                unreachable!()
            };
            let root = Root::new(value, &digest(value), offset, record.roles());
            self.roots.write(root_pos, &root.0[..]);
            self.bytes.write(offset, value.as_bytes());
            offset += value.len();
            for (part_offset, part) in spelling::parts(value) {
                self.parts.write(
                    part_id * Part::SIZE,
                    &Part::new(id, part_offset, part.len()).bytes()[..],
                );
                for recipe in
                    spelling::recipes(part_offset == 0 && part.len() == value.len(), part.len())
                {
                    let lane = recipe.lane();
                    let anchor = recipe.anchor(part);
                    let (bucket, fingerprint) = self.hash.location(lane, &anchor);
                    let entry = Entry::new(part_id, recipe, self.heads.get(bucket), fingerprint);
                    self.entries
                        .write(entry_id * Entry::SIZE, &entry.bytes()[..]);
                    entry_id += 1;
                    self.heads.set(bucket, entry_id as u32);
                    let mask = 1 << (anchor.width - 1);
                    match lane {
                        Lane::Folded | Lane::Base64 => {
                            self.masks[lane as usize][*anchor.packed as u8 as usize] |= mask
                        }
                        Lane::Unicode => *self.scalar_widths |= mask,
                    }
                }
                part_id += 1;
            }
        }
        self.layout = plan.layout;
    }
}

fn digest(value: &str) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(Sha256::digest(value.as_bytes()).into())
}

struct Plan {
    layout: Layout,
    staging: Pages<STAGING_PAGES>,
    len: usize,
    heads: HeadSet,
}

impl Plan {
    fn new<'a>(
        index: &Index,
        candidates: impl Iterator<Item = Candidate<'a>> + Clone,
    ) -> Result<Self, AdmissionError> {
        let mut plan = Self {
            layout: index.layout,
            staging: Pages::new()?,
            len: 0,
            heads: HeadSet::default(),
        };
        for (position, candidate) in candidates.clone().enumerate() {
            if candidate.value.is_empty() {
                continue;
            }
            plan.stage(index, candidates.clone(), position, candidate)?;
        }
        if plan.layout.bound() > MAX_BOUND {
            return Err(AdmissionError::Limit);
        }
        Ok(plan)
    }

    fn stage<'a>(
        &mut self,
        index: &Index,
        candidates: impl Iterator<Item = Candidate<'a>> + Clone,
        position: usize,
        candidate: Candidate<'_>,
    ) -> Result<(), AdmissionError> {
        let value = candidate.value;
        let source = candidate.source;
        if value.len() > SOURCE_BYTES[source as usize] {
            return Err(AdmissionError::Limit);
        }
        if matches!(source, Source::Wire | Source::Derived) && value.as_bytes().contains(&b'\n')
            || matches!(source, Source::Derived) && value.trim() != value
        {
            return Err(AdmissionError::InvalidAlias);
        }
        let digest = digest(value);
        let staged = self.records().enumerate().find(|(_, record)| {
            record.digest_is(&digest)
                && candidates
                    .clone()
                    .nth(record.candidate())
                    .is_some_and(|candidate| candidate.value == value)
        });
        if let Some((record_pos, mut record)) = staged {
            if record.roles() & source.mask() == 0 {
                self.layout.add_source(source, value.len())?;
                record.add_role(source);
                self.staging.write(record_pos * RECORD_SIZE, &record.0[..]);
            }
            return Ok(());
        }
        let existing = index.find_root(value, &digest);
        let (id, roles) = existing.unwrap_or((self.layout.roots, 0));
        if roles & source.mask() != 0 {
            return Ok(());
        }
        self.layout.add_source(source, value.len())?;
        if existing.is_none() {
            self.size_value(index, value)?;
        }
        let next = self
            .len
            .checked_add(1)
            .filter(|n| *n <= MAX_ROOTS)
            .ok_or(AdmissionError::Limit)?;
        let position = u32::try_from(position).map_err(|_| AdmissionError::Limit)?;
        self.staging.reserve(next * RECORD_SIZE)?;
        let record = Record::new(&digest, position, id as u16, roles | source.mask());
        self.staging.write(self.len * RECORD_SIZE, &record.0[..]);
        self.len = next;
        Ok(())
    }

    fn size_value(&mut self, index: &Index, value: &str) -> Result<(), AdmissionError> {
        self.layout.bytes = add(self.layout.bytes, value.len(), MAX_BYTES)?;
        self.layout.roots = add(self.layout.roots, 1, MAX_ROOTS)?;
        for (offset, part) in spelling::parts(value) {
            self.layout.parts = add(self.layout.parts, 1, MAX_PARTS)?;
            for recipe in spelling::recipes(offset == 0 && part.len() == value.len(), part.len()) {
                self.layout.entries = add(self.layout.entries, 1, MAX_ENTRIES)?;
                let (bucket, _) = index.hash.location(recipe.lane(), &recipe.anchor(part));
                self.heads.insert(bucket / HEADS_PER_PAGE);
            }
        }
        Ok(())
    }

    fn records(&self) -> impl Iterator<Item = Record> + '_ {
        (0..self.len).map(|index| Record(self.staging.read(index * RECORD_SIZE)))
    }
}

impl Layout {
    fn add_source(&mut self, source: Source, length: usize) -> Result<(), AdmissionError> {
        let id = source as usize;
        self.source_values[id] = add(self.source_values[id], 1, SOURCE_VALUES[id])?;
        self.source_bytes[id] = add(self.source_bytes[id], length, SOURCE_BYTES[id])?;
        Ok(())
    }
}

fn add(current: usize, extra: usize, limit: usize) -> Result<usize, AdmissionError> {
    current
        .checked_add(extra)
        .filter(|n| *n <= limit)
        .ok_or(AdmissionError::Limit)
}

struct Record(Zeroizing<[u8; RECORD_SIZE]>);

impl Record {
    fn new(digest: &[u8; 32], candidate: u32, root: u16, roles: u8) -> Self {
        let mut record = Zeroizing::new([0; RECORD_SIZE]);
        record[..DIGEST_PREFIX].copy_from_slice(&digest[..DIGEST_PREFIX]);
        record[24..28].copy_from_slice(&candidate.to_le_bytes());
        record[28..30].copy_from_slice(&root.to_le_bytes());
        record[30] = roles;
        Self(record)
    }

    fn digest_is(&self, digest: &[u8; 32]) -> bool {
        self.0[..DIGEST_PREFIX] == digest[..DIGEST_PREFIX]
    }

    fn candidate(&self) -> usize {
        let mut bytes = Zeroizing::new([0; 4]);
        bytes.copy_from_slice(&self.0[24..28]);
        u32::from_le_bytes(*bytes) as usize
    }

    fn root(&self) -> usize {
        usize::from(u16::from_le_bytes([self.0[28], self.0[29]]))
    }

    fn roles(&self) -> u8 {
        self.0[30]
    }

    fn add_role(&mut self, source: Source) {
        self.0[30] |= source.mask();
    }
}
