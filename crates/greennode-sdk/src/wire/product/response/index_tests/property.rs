use super::{Candidate, Selector, Source, ample_work, seeded_index};

const ENCODINGS: [(data_encoding::Encoding, &[u8]); 2] = [
    (data_encoding::BASE64, b"+/"),
    (data_encoding::BASE64URL, b"-_"),
];

struct Rand(u64);

impl Rand {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn text(&mut self, len: usize) -> String {
        const CHARS: [char; 23] = [
            'a', 'b', 'C', 'Q', 'f', '9', '1', '7', 'z', '-', '_', '+', '/', '!', '>', '%', 'é',
            'ÿ', 'ſ', '雪', '😀', ':', '~',
        ];
        (0..len)
            .map(|_| CHARS[self.next() as usize % CHARS.len()])
            .collect()
    }
}

#[derive(Clone, Copy)]
enum Acceptance {
    Literal,
    Hex,
    Stable,
    Whole(&'static [u8]),
}

struct Spelling {
    bytes: Vec<u8>,
    kind: Acceptance,
}

fn ascii_fold(byte: u8) -> u8 {
    if byte.is_ascii_uppercase() {
        byte + 32
    } else {
        byte
    }
}

fn expanded(values: &[&str]) -> Vec<Spelling> {
    let mut forms = Vec::new();
    for &value in values {
        for part in std::iter::once(value).chain(
            value
                .lines()
                .map(str::trim)
                .filter(|line| line.len() >= 8 && *line != value),
        ) {
            forms.push(Spelling {
                bytes: part.bytes().map(ascii_fold).collect(),
                kind: Acceptance::Literal,
            });
            forms.push(Spelling {
                bytes: data_encoding::HEXLOWER.encode(part.as_bytes()).into_bytes(),
                kind: Acceptance::Hex,
            });
            for (encoding, symbols) in &ENCODINGS {
                if part == value && value.len() <= 5 {
                    let padded = encoding.encode(part.as_bytes());
                    forms.push(Spelling {
                        bytes: padded.clone().into_bytes(),
                        kind: Acceptance::Whole(symbols),
                    });
                    forms.push(Spelling {
                        bytes: padded.trim_end_matches('=').as_bytes().to_vec(),
                        kind: Acceptance::Whole(symbols),
                    });
                }
                for offset in 0..3 {
                    let mut bytes = vec![0; offset];
                    bytes.extend_from_slice(part.as_bytes());
                    let envelope = encoding.encode(&bytes);
                    let start = (offset * 8).div_ceil(6);
                    let end = (bytes.len() * 8) / 6;
                    if end >= start + 7 {
                        forms.push(Spelling {
                            bytes: envelope.as_bytes()[start..end].to_vec(),
                            kind: Acceptance::Stable,
                        });
                    }
                }
            }
        }
    }
    forms
}

fn exhaustive(input: &[u8], forms: &[Spelling], decoded: bool, strict: bool) -> bool {
    forms.iter().any(|spelling| {
        let width = spelling.bytes.len();
        let folded = matches!(spelling.kind, Acceptance::Literal | Acceptance::Hex);
        if matches!(spelling.kind, Acceptance::Literal) && decoded && !strict && width <= 5 {
            return false;
        }
        let boundary = match spelling.kind {
            Acceptance::Hex if width < 7 => Some(b"".as_slice()),
            Acceptance::Whole(symbols) if width < 8 => Some(symbols),
            _ => None,
        };
        input.windows(width).enumerate().any(|(begin, candidate)| {
            let equal = if folded {
                candidate.iter().copied().map(ascii_fold).eq(spelling
                    .bytes
                    .iter()
                    .copied()
                    .map(ascii_fold))
            } else {
                candidate == spelling.bytes
            };
            equal
                && (strict
                    || boundary.is_none_or(|symbols| {
                        begin
                            .checked_sub(1)
                            .and_then(|i| input.get(i))
                            .into_iter()
                            .chain(input.get(begin + width))
                            .all(|byte| !byte.is_ascii_alphanumeric() && !symbols.contains(byte))
                    }))
        })
    })
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "sdk-matcher.md tests ASCII-folded credential byte inputs"
)]
fn random_insertions_agree_with_exhaustively_expanded_spellings() {
    let mut rng = Rand(0x32a7_4981_be42_fdf1);
    for trial in 0..40 {
        let short = rng.text(trial % 6 + 1);
        let value = rng.text(trial % 23 + 8);
        let multiline = format!(
            " \t{}  \r\n\r\n{} \n {}  ",
            rng.text(12),
            rng.text(10),
            rng.text(3)
        );
        let alias = format!(" Bearer {value} ");
        let values = [short.as_str(), &value, &multiline, &alias];
        let mut index = seeded_index();
        index
            .append(&[
                Candidate::new(&short, Source::Raw),
                Candidate::new(&value, Source::Raw),
            ])
            .unwrap();
        index
            .append(&[
                Candidate::new(&multiline, Source::Local),
                Candidate::new(&alias, Source::Wire),
            ])
            .unwrap();
        let view_selection = index.select(Selector::all(), &mut ample_work()).unwrap();
        let view = index.view(&view_selection);
        let spellings = expanded(&values);
        let body = (0..32).map(|_| rng.next() as u8).collect::<Vec<_>>();
        let mut cases = vec![body.clone()];
        for spelling in &spellings {
            let mut inserted = spelling.bytes.clone();
            if matches!(spelling.kind, Acceptance::Literal | Acceptance::Hex) && rng.next() & 1 != 0
            {
                inserted.make_ascii_uppercase();
            }
            for position in [0, rng.next() as usize % body.len(), body.len()] {
                let mut text = Vec::new();
                text.extend_from_slice(&body[..position]);
                text.extend_from_slice(&inserted);
                text.extend_from_slice(&body[position..]);
                cases.push(text);
            }
        }
        for (case, input) in cases.iter().enumerate() {
            for (decoded, strict) in [(false, false), (true, false), (false, true), (true, true)] {
                assert_eq!(
                    view.forms(input, decoded, strict, &mut ample_work()),
                    Some(exhaustive(input, &spellings, decoded, strict)),
                    "trial {trial}, body {case}, decoded {decoded}, strict {strict}"
                );
            }
            let raw = values.iter().any(|value| {
                input
                    .windows(value.len())
                    .any(|needle| needle == value.as_bytes())
            });
            assert_eq!(
                view.raw(input, &mut ample_work()),
                Some(raw),
                "trial {trial}, body {case}"
            );
        }
    }
}

pub(super) fn reference(input: &[u8], values: &[&str], decoded: bool, strict: bool) -> bool {
    exhaustive(input, &expanded(values), decoded, strict)
}
