use zeroize::Zeroizing;

use super::spelling::{self, Recipe};

const OFFSET_BITS: usize = 21;
const OFFSET_MASK: u64 = (1 << OFFSET_BITS) - 1;
const ROLE_OFFSET: usize = 2 * OFFSET_BITS;
const SCREENING_OFFSET: usize = ROLE_OFFSET + 8;
const PART_BITS: usize = 16;
const RECIPE_BITS: usize = 4;
const NEXT_BITS: usize = 18;
const RECIPE_OFFSET: usize = PART_BITS;
const NEXT_OFFSET: usize = RECIPE_OFFSET + RECIPE_BITS;
const FINGERPRINT_OFFSET: usize = NEXT_OFFSET + NEXT_BITS;

const _: () = {
    assert!(super::MAX_BYTES < (1 << OFFSET_BITS));
    assert!(super::MAX_ROOTS <= (1 << 11));
    assert!(super::MAX_PARTS <= (1 << PART_BITS));
    assert!(super::MAX_ENTRIES < (1 << NEXT_BITS));
};

fn word(bytes: &[u8]) -> u64 {
    let mut value = Zeroizing::new([0; 8]);
    value.copy_from_slice(bytes);
    u64::from_le_bytes(*value)
}

pub(super) struct Root(pub(super) Zeroizing<[u8; Self::SIZE]>);

impl Root {
    pub(super) const SIZE: usize = 48;

    pub(super) fn new(value: &str, digest: &[u8; 32], offset: usize, roles: u8) -> Self {
        let mut data = Zeroizing::new([0; Self::SIZE]);
        data[..32].copy_from_slice(digest);
        let packed = offset as u64
            | ((value.len() as u64) << OFFSET_BITS)
            | (u64::from(roles) << ROLE_OFFSET);
        data[32..40].copy_from_slice(&Zeroizing::new(packed.to_le_bytes())[..]);
        let mut strict = spelling::base64_len(value.len());
        let mut ordinary = if strict < 7 { 0 } else { strict };
        for (_, part) in spelling::parts(value).skip(1) {
            let len = spelling::base64_len(part.len());
            strict = strict.min(len);
            ordinary = if ordinary == 0 {
                len
            } else {
                ordinary.min(len)
            };
        }
        data[40..44].copy_from_slice(&Zeroizing::new((ordinary as u32).to_le_bytes())[..]);
        data[44..48].copy_from_slice(&Zeroizing::new((strict as u32).to_le_bytes())[..]);
        Self(data)
    }

    pub(super) fn digest_is(&self, digest: &[u8; 32]) -> bool {
        self.0[..32] == *digest
    }

    pub(super) fn offset(&self) -> usize {
        (word(&self.0[32..40]) & OFFSET_MASK) as usize
    }

    pub(super) fn len(&self) -> usize {
        ((word(&self.0[32..40]) >> OFFSET_BITS) & OFFSET_MASK) as usize
    }

    pub(super) fn roles(&self) -> u8 {
        (word(&self.0[32..40]) >> ROLE_OFFSET) as u8
    }

    pub(super) fn add_roles(&mut self, roles: u8) {
        let packed = word(&self.0[32..40]) | (u64::from(roles) << ROLE_OFFSET);
        self.0[32..40].copy_from_slice(&Zeroizing::new(packed.to_le_bytes())[..]);
    }

    pub(super) fn add_screening_roles(&mut self, roles: u8) -> bool {
        let before = word(&self.0[32..40]);
        let after = before | (u64::from(roles) << SCREENING_OFFSET);
        if after == before {
            return false;
        }
        self.0[32..40].copy_from_slice(&Zeroizing::new(after.to_le_bytes())[..]);
        true
    }

    pub(super) fn screening_roles(&self) -> u8 {
        (word(&self.0[32..40]) >> SCREENING_OFFSET) as u8
    }

    pub(super) fn minima(&self) -> [usize; 2] {
        let minima = word(&self.0[40..48]);
        [minima as u32 as usize, (minima >> 32) as usize]
    }
}

pub(super) struct Part(Zeroizing<u64>);

impl Part {
    pub(super) const SIZE: usize = 8;

    pub(super) fn new(root: usize, offset: usize, len: usize) -> Self {
        let packed = offset as u64 | ((len as u64) << OFFSET_BITS) | ((root as u64) << ROLE_OFFSET);
        Self(Zeroizing::new(packed))
    }

    pub(super) fn from_bytes(bytes: Zeroizing<[u8; Self::SIZE]>) -> Self {
        Self(Zeroizing::new(u64::from_le_bytes(*bytes)))
    }

    pub(super) fn bytes(&self) -> Zeroizing<[u8; Self::SIZE]> {
        Zeroizing::new(self.0.to_le_bytes())
    }

    pub(super) fn root(&self) -> usize {
        (*self.0 >> ROLE_OFFSET) as usize
    }

    pub(super) fn offset(&self) -> usize {
        (*self.0 & OFFSET_MASK) as usize
    }

    pub(super) fn len(&self) -> usize {
        ((*self.0 >> OFFSET_BITS) & OFFSET_MASK) as usize
    }
}

pub(super) struct Entry(Zeroizing<u64>);

impl Entry {
    pub(super) const SIZE: usize = 8;

    pub(super) fn new(part: usize, recipe: Recipe, next: u32, fingerprint: u32) -> Self {
        let packed = part as u64
            | ((recipe as u64) << RECIPE_OFFSET)
            | (u64::from(next) << NEXT_OFFSET)
            | (u64::from(fingerprint) << FINGERPRINT_OFFSET);
        Self(Zeroizing::new(packed))
    }

    pub(super) fn from_bytes(bytes: Zeroizing<[u8; Self::SIZE]>) -> Self {
        Self(Zeroizing::new(u64::from_le_bytes(*bytes)))
    }

    pub(super) fn bytes(&self) -> Zeroizing<[u8; Self::SIZE]> {
        Zeroizing::new(self.0.to_le_bytes())
    }

    pub(super) fn part(&self) -> usize {
        (*self.0 & ((1 << PART_BITS) - 1)) as usize
    }

    pub(super) fn recipe(&self) -> Recipe {
        Recipe::from_id(((*self.0 >> RECIPE_OFFSET) & ((1 << RECIPE_BITS) - 1)) as usize)
    }

    pub(super) fn next(&self) -> u32 {
        ((*self.0 >> NEXT_OFFSET) & ((1 << NEXT_BITS) - 1)) as u32
    }

    pub(super) fn fingerprint(&self) -> u32 {
        (*self.0 >> FINGERPRINT_OFFSET) as u32
    }
}
