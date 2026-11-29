use zeroize::Zeroizing;

const HEX: &[u8; 16] = b"0123456789abcdef";
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const RECIPES: [Recipe; 9] = [
    Recipe::Literal,
    Recipe::Hex,
    Recipe::Stable0,
    Recipe::Stable1,
    Recipe::Stable2,
    Recipe::Padded,
    Recipe::Unpadded,
    Recipe::Unicode,
    Recipe::GoEscaped,
];

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Recipe {
    Literal,
    Hex,
    Stable0,
    Stable1,
    Stable2,
    Padded,
    Unpadded,
    Unicode,
    GoEscaped,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    Folded,
    Base64,
    Unicode,
}

impl Lane {
    #[expect(
        clippy::disallowed_methods,
        reason = "sdk-matcher.md specifies ASCII folding for literal and hex lanes"
    )]
    pub(super) const fn normalize(self, byte: u8) -> u8 {
        match self {
            Self::Folded => byte.to_ascii_lowercase(),
            Self::Base64 => match byte {
                b'-' => b'+',
                b'_' => b'/',
                _ => byte,
            },
            Self::Unicode => byte,
        }
    }
}

impl Recipe {
    pub(super) fn from_id(id: usize) -> Self {
        RECIPES[id]
    }

    pub(super) const fn lane(self) -> Lane {
        match self {
            Self::Literal | Self::Hex => Lane::Folded,
            Self::Stable0 | Self::Stable1 | Self::Stable2 | Self::Padded | Self::Unpadded => {
                Lane::Base64
            }
            Self::Unicode | Self::GoEscaped => Lane::Unicode,
        }
    }

    fn aligned(self) -> Option<usize> {
        match self {
            Self::Stable0 => Some(0),
            Self::Stable1 => Some(1),
            Self::Stable2 => Some(2),
            _ => None,
        }
    }

    pub(super) fn len(self, len: usize) -> usize {
        match self {
            Self::Literal => len,
            Self::Hex => len * 2,
            Self::Padded => len.div_ceil(3) * 4,
            Self::Unpadded => base64_len(len),
            Self::Stable0 | Self::Stable1 | Self::Stable2 => {
                let offset = self as usize - Self::Stable0 as usize;
                (offset + len) * 8 / 6 - base64_len(offset)
            }
            Self::Unicode | Self::GoEscaped => 0,
        }
    }

    pub(super) fn byte(self, len: usize, i: usize, byte: impl Fn(usize) -> u8) -> u8 {
        match self {
            Self::Literal => byte(i),
            Self::Hex => {
                let value = byte(i / 2);
                let nibble = if i.is_multiple_of(2) {
                    value >> 4
                } else {
                    value & 15
                };
                HEX[usize::from(nibble)]
            }
            Self::Padded | Self::Unpadded | Self::Stable0 | Self::Stable1 | Self::Stable2 => {
                if self == Self::Padded && i >= base64_len(len) {
                    return b'=';
                }
                let alignment = self.aligned().unwrap_or_default();
                let bit = (base64_len(alignment) + i) * 6 - alignment * 8;
                let offset = bit / 8;
                let high = byte(offset);
                let low = if offset + 1 < len {
                    byte(offset + 1)
                } else {
                    0
                };
                let sextet = (u16::from_be_bytes([high, low]) >> (10 - bit % 8)) & 63;
                BASE64[usize::from(sextet)]
            }
            Self::Unicode | Self::GoEscaped => unreachable!(),
        }
    }

    pub(super) fn anchor(self, part: &str) -> Anchor {
        if self.lane() == Lane::Unicode {
            return Anchor::scalars(reversed(part.chars().rev(), self == Self::GoEscaped));
        }
        let len = self.len(part.len());
        let width = len.min(8);
        let lane = self.lane();
        let mut packed = Zeroizing::new(0u64);
        for i in len - width..len {
            let byte = self.byte(part.len(), i, |n| part.as_bytes()[n]);
            *packed = (*packed << 8) | u64::from(lane.normalize(byte));
        }
        Anchor::new(width, *packed)
    }
}

pub(super) const fn base64_len(len: usize) -> usize {
    (len * 8).div_ceil(6)
}

pub(super) fn parts(value: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut previous = None;
    std::iter::once((0, value)).chain(
        value
            .split_inclusive('\n')
            .scan(0, |offset, line| {
                let trimmed = line.trim_start();
                let start = *offset + line.len() - trimmed.len();
                *offset += line.len();
                Some((start, trimmed.trim_end()))
            })
            .filter(move |&(_, trimmed)| {
                if trimmed.len() < 8 || trimmed == value || previous == Some(trimmed) {
                    return false;
                }
                previous = Some(trimmed);
                true
            }),
    )
}

pub(super) fn recipes(full: bool, len: usize) -> impl Iterator<Item = Recipe> {
    RECIPES.into_iter().filter(move |recipe| match recipe {
        Recipe::Literal | Recipe::Hex => true,
        Recipe::Padded | Recipe::Unpadded => full && len < 6,
        Recipe::Stable0 | Recipe::Stable1 | Recipe::Stable2 => recipe.len(len) >= 7,
        Recipe::Unicode | Recipe::GoEscaped => full,
    })
}

pub(super) struct Anchor {
    pub(super) width: usize,
    pub(super) packed: Zeroizing<u64>,
}

impl Anchor {
    pub(super) fn new(width: usize, packed: u64) -> Self {
        Self {
            width,
            packed: Zeroizing::new(packed),
        }
    }

    pub(super) fn scalars(mut chars: impl Iterator<Item = char>) -> Self {
        let first = chars.next().map_or(0, |ch| u64::from(u32::from(fold(ch))));
        match chars.next() {
            Some(ch) => Self::new(2, first | (u64::from(u32::from(fold(ch))) << 32)),
            None => Self::new(1, first),
        }
    }
}

pub(super) fn reversed(
    chars: impl Iterator<Item = char>,
    escaped: bool,
) -> impl Iterator<Item = char> {
    chars.flat_map(move |ch| Escape::new(ch, escaped).rev())
}

struct Escape {
    literal: Zeroizing<Option<char>>,
    bytes: Zeroizing<[u8; 6]>,
    remaining: std::ops::Range<usize>,
}

impl Escape {
    fn new(ch: char, escaped: bool) -> Self {
        let mut escape = Self {
            literal: Zeroizing::new(Some(ch)),
            bytes: Zeroizing::new([0; 6]),
            remaining: 0..0,
        };
        if !escaped {
            return escape;
        }
        let short = match ch {
            '"' => b'"',
            '\\' => b'\\',
            '\x08' => b'b',
            '\x0c' => b'f',
            '\n' => b'n',
            '\r' => b'r',
            '\t' => b't',
            _ => 0,
        };
        if short != 0 {
            *escape.literal = None;
            escape.bytes[..2].copy_from_slice(&[b'\\', short]);
            escape.remaining = 0..2;
        } else if matches!(
            ch,
            '\0'..='\x1f' | '<' | '>' | '&' | '\u{2028}' | '\u{2029}'
        ) {
            *escape.literal = None;
            escape.bytes[..2].copy_from_slice(b"\\u");
            let point = ch as usize;
            for (byte, shift) in escape.bytes[2..].iter_mut().zip([12, 8, 4, 0]) {
                *byte = HEX[(point >> shift) & 15];
            }
            escape.remaining = 0..6;
        }
        escape
    }
}

impl Iterator for Escape {
    type Item = char;

    fn next(&mut self) -> Option<Self::Item> {
        self.literal
            .take()
            .or_else(|| self.remaining.next().map(|i| char::from(self.bytes[i])))
    }
}

impl DoubleEndedIterator for Escape {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.literal.take().or_else(|| {
            self.remaining
                .next_back()
                .map(|i| char::from(self.bytes[i]))
        })
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "sdk-matcher.md preserves the credential Unicode folding lane"
)]
pub(super) fn fold(ch: char) -> char {
    let mut lower = ch.to_lowercase();
    let first = lower.next().unwrap_or(ch);
    if lower.next().is_some() {
        return ch;
    }
    match first {
        'ſ' => 's',
        'ι' | 'ι' => '\u{345}',
        'μ' => 'µ',
        'ς' => 'σ',
        'ϐ' => 'β',
        'ϑ' => 'θ',
        'ϕ' => 'φ',
        'ϖ' => 'π',
        'ϰ' => 'κ',
        'ϱ' => 'ρ',
        'ϵ' => 'ε',
        'ᲀ' => 'в',
        'ᲁ' => 'д',
        'ᲂ' => 'о',
        'ᲃ' => 'с',
        'ᲄ' | 'ᲅ' => 'т',
        'ᲆ' => 'ъ',
        'ᲇ' => 'ѣ',
        'ꙋ' => 'ᲈ',
        'ẛ' => 'ṡ',
        'ΐ' => 'ΐ',
        'ΰ' => 'ΰ',
        'ﬆ' => 'ﬅ',
        _ => first,
    }
}
