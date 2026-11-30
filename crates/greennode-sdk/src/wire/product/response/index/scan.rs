use std::ops::Range;
use zeroize::Zeroizing;

use super::{
    Index, MAX_ROOTS,
    packed::{Part, Root},
    spelling::{self, Anchor, Lane, Recipe},
};

const MAX_SPANS: usize = 4096;
const SHORT_HISTORY_SPAN: usize = 8;

#[derive(Clone, Copy, Default)]
pub(crate) struct Selector {
    roots: [u64; MAX_ROOTS.div_ceil(64)],
    traversal: Option<(bool, [usize; 2])>,
    #[cfg(test)]
    roles: u8,
}

impl Selector {
    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.roots
            .iter()
            .map(|bits| bits.count_ones() as usize)
            .sum()
    }

    pub(crate) fn insert(&mut self, root: usize) {
        self.roots[root / 64] |= 1 << (root % 64);
    }

    #[cfg(test)]
    pub(crate) fn all() -> Self {
        Self {
            roles: u8::MAX,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn only(source: super::Source) -> Self {
        Self {
            roles: source.mask(),
            ..Self::default()
        }
    }

    pub(in crate::wire::product) fn with_traversal(
        mut self,
        traversal: (bool, [usize; 2]),
    ) -> Self {
        self.traversal = Some(traversal);
        self
    }

    fn allows(&self, id: usize, _root: &Root) -> bool {
        #[cfg(test)]
        if self.roles != 0 {
            return self.roles & _root.roles() != 0;
        }
        self.roots[id / 64] & (1 << (id % 64)) != 0
    }
}

pub(crate) struct Selection {
    selector: Selector,
    minima: [usize; 2],
    empty: bool,
}

impl Selection {
    pub(in crate::wire::product) fn traversal(&self) -> (bool, [usize; 2]) {
        (self.empty, self.minima)
    }
}

pub(crate) enum HistoryMatch {
    Spans(Vec<Range<usize>>),
    WholeField,
}

pub(crate) struct View<'a> {
    index: &'a Index,
    selection: &'a Selection,
}

impl Index {
    pub(crate) fn select(&self, selector: Selector, work: &mut usize) -> Option<Selection> {
        if let Some((empty, minima)) = selector.traversal {
            debit(work)?;
            return Some(Selection {
                selector,
                minima,
                empty,
            });
        }
        let mut minima = [0; 2];
        let mut empty = true;
        for id in 0..self.layout.roots {
            debit(work)?;
            let root = self.root(id);
            if selector.allows(id, &root) {
                empty = false;
                for (kept, found) in minima.iter_mut().zip(root.minima()) {
                    if *kept == 0 || (found != 0 && found < *kept) {
                        *kept = found;
                    }
                }
            }
        }
        Some(Selection {
            selector,
            minima,
            empty,
        })
    }

    pub(crate) fn view<'a>(&'a self, selection: &'a Selection) -> View<'a> {
        View {
            index: self,
            selection,
        }
    }
}

impl View<'_> {
    pub(crate) fn is_empty(&self) -> bool {
        self.selection.empty
    }

    pub(crate) fn can_decode_base64(&self, len: usize, strict: bool) -> bool {
        let minimum = self.selection.minima[usize::from(strict)];
        minimum != 0 && len >= minimum
    }

    pub(crate) fn forms(
        &self,
        input: &[u8],
        decoded: bool,
        strict: bool,
        work: &mut usize,
    ) -> Option<bool> {
        self.bytes(input, Mode::Forms { decoded, strict }, work, |_, _| {
            Some(true)
        })
    }

    pub(crate) fn raw(&self, input: &[u8], work: &mut usize) -> Option<bool> {
        self.bytes(input, Mode::Raw, work, |_, _| Some(true))
    }

    pub(crate) fn raw_spans(
        &self,
        input: &[u8],
        minimum: usize,
        work: &mut usize,
    ) -> Option<Vec<Range<usize>>> {
        let mut spans = Spans::default();
        self.bytes(input, Mode::Raw, work, |span, work| {
            if span.len() < minimum {
                return None;
            }
            spans.push(span, work)?;
            Some(false)
        })?;
        Some(spans.0)
    }

    fn bytes(
        &self,
        input: &[u8],
        mode: Mode,
        work: &mut usize,
        mut accept: impl FnMut(Range<usize>, &mut usize) -> Option<bool>,
    ) -> Option<bool> {
        if self.selection.empty {
            return Some(false);
        }
        let index = self.index;
        let mut lanes = [Windows::<8>::new(), Windows::<8>::new()];
        for (position, &byte) in input.iter().enumerate() {
            debit(work)?;
            let end = position + 1;
            for lane in [Lane::Folded, Lane::Base64] {
                if lane == Lane::Base64 && mode == Mode::Raw {
                    break;
                }
                let byte = lane.normalize(byte);
                let windows = &mut lanes[lane as usize];
                windows.push(u64::from(byte), 8);
                let mut widths = index.masks[lane as usize][usize::from(byte)] & available(end, 8);
                while widths != 0 {
                    let slot = widths.trailing_zeros() as usize;
                    widths &= widths - 1;
                    let Some(anchor) = windows.anchor(slot, 8) else {
                        continue;
                    };
                    let position = BytePosition {
                        input,
                        end,
                        mode,
                        anchor: &anchor,
                    };
                    let result = self.walk(lane, &anchor, work, |recipe, part, root, work| {
                        self.byte_candidate(&position, recipe, part, root, work, &mut accept)
                    })?;
                    match result {
                        Visit::Stop => return Some(true),
                        Visit::NoAnchor => windows.remember(&anchor),
                        Visit::Anchor => {}
                    }
                }
            }
        }
        Some(false)
    }

    fn byte_candidate(
        &self,
        position: &BytePosition<'_>,
        recipe: Recipe,
        part: &Part,
        root: &Root,
        work: &mut usize,
        accept: &mut impl FnMut(Range<usize>, &mut usize) -> Option<bool>,
    ) -> Option<Visit> {
        let BytePosition {
            input,
            end,
            mode,
            anchor,
        } = *position;
        if !mode.permits(recipe, part, root) {
            return Some(Visit::NoAnchor);
        }
        let source_len = part.len();
        let len = recipe.len(source_len);
        let width = len.min(8);
        if width != anchor.width {
            return Some(Visit::NoAnchor);
        }
        debit(work)?;
        let source_offset = root.offset() + part.offset();
        let source = |i| self.index.bytes.byte(source_offset + i);
        let lane = recipe.lane();
        let mut packed = Zeroizing::new(0u64);
        for position in len - width..len {
            let expected = lane.normalize(recipe.byte(source_len, position, source));
            *packed = (*packed << 8) | u64::from(expected);
        }
        if *packed != *anchor.packed {
            return Some(Visit::NoAnchor);
        }
        let Some(start) = end.checked_sub(len) else {
            return Some(Visit::Anchor);
        };
        if mode.matches(input, start..end, recipe, source_len, source, work)?
            && accept(start..end, work)?
        {
            Some(Visit::Stop)
        } else {
            Some(Visit::Anchor)
        }
    }

    pub(crate) fn history_spans(&self, input: &str, work: &mut usize) -> Option<HistoryMatch> {
        let mut spans = Spans::default();
        if self.selection.empty {
            return Some(HistoryMatch::Spans(spans.0));
        }
        let mut windows = Windows::<2>::new();
        for (count, (position, ch)) in input.char_indices().enumerate() {
            debit(work)?;
            let end = position + ch.len_utf8();
            windows.push(u64::from(u32::from(spelling::fold(ch))), 32);
            let widths = *self.index.scalar_widths & available(count + 1, 2);
            for slot in 0..2 {
                if widths & (1 << slot) == 0 {
                    continue;
                }
                let Some(anchor) = windows.anchor(slot, 32) else {
                    continue;
                };
                let result = self.walk(Lane::Unicode, &anchor, work, |recipe, _, root, work| {
                    let expected =
                        || spelling::reversed(self.scalars(root), recipe == Recipe::GoEscaped);
                    let spelling_anchor = Anchor::scalars(expected());
                    if spelling_anchor.width != anchor.width {
                        return Some(Visit::NoAnchor);
                    }
                    debit(work)?;
                    if *spelling_anchor.packed != *anchor.packed {
                        return Some(Visit::NoAnchor);
                    }
                    let mut start = end;
                    let mut actual = input[..end].char_indices().rev();
                    for next in expected() {
                        debit(work)?;
                        match actual.next() {
                            Some((position, ch)) if spelling::fold(ch) == spelling::fold(next) => {
                                start = position
                            }
                            _ => return Some(Visit::Anchor),
                        }
                    }
                    if end - start < SHORT_HISTORY_SPAN {
                        return Some(Visit::Stop);
                    }
                    spans.push(start..end, work)?;
                    Some(Visit::Anchor)
                })?;
                if result == Visit::Stop {
                    return Some(HistoryMatch::WholeField);
                }
                if result == Visit::NoAnchor {
                    windows.remember(&anchor);
                }
            }
        }
        Some(HistoryMatch::Spans(spans.0))
    }

    fn scalars(&self, root: &Root) -> impl Iterator<Item = char> + '_ {
        let index = self.index;
        let begin = root.offset();
        let mut end = begin + root.len();
        std::iter::from_fn(move || {
            if end == begin {
                return None;
            }
            let mut scratch = Zeroizing::new([0; 4]);
            for i in (0..4).rev() {
                end -= 1;
                let byte = index.bytes.byte(end);
                scratch[i] = byte;
                if byte & 0xc0 != 0x80 {
                    return std::str::from_utf8(&scratch[i..]).ok()?.chars().next();
                }
            }
            None
        })
    }

    fn walk(
        &self,
        lane: Lane,
        anchor: &Anchor,
        work: &mut usize,
        mut visit: impl FnMut(Recipe, &Part, &Root, &mut usize) -> Option<Visit>,
    ) -> Option<Visit> {
        let index = self.index;
        let (bucket, fingerprint) = index.hash.location(lane, anchor);
        let mut id = index.heads.get(bucket);
        let mut result = Visit::NoAnchor;
        while id != 0 {
            debit(work)?;
            let entry = index.entry(id);
            id = entry.next();
            let recipe = entry.recipe();
            if entry.fingerprint() != fingerprint || recipe.lane() != lane {
                continue;
            }
            let part = index.part(entry.part());
            let root = index.root(part.root());
            if !self.selection.selector.allows(part.root(), &root) {
                continue;
            }
            match visit(recipe, &part, &root, work)? {
                Visit::Stop => return Some(Visit::Stop),
                Visit::Anchor => result = Visit::Anchor,
                Visit::NoAnchor => {}
            }
        }
        Some(result)
    }
}

fn available(positions: usize, max: usize) -> u8 {
    ((1u16 << positions.min(max)) - 1) as u8
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    NoAnchor,
    Anchor,
    Stop,
}

struct Windows<const N: usize> {
    window: Zeroizing<u64>,
    negative: Zeroizing<[u64; N]>,
    cached: Zeroizing<u8>,
}

impl<const N: usize> Windows<N> {
    fn new() -> Self {
        Self {
            window: Zeroizing::new(0),
            negative: Zeroizing::new([0; N]),
            cached: Zeroizing::new(0),
        }
    }

    fn push(&mut self, value: u64, bits: usize) {
        *self.window = (*self.window << bits) | value;
    }

    fn anchor(&self, slot: usize, bits: usize) -> Option<Anchor> {
        let width = slot + 1;
        let packed = *self.window & (u64::MAX >> (64 - width * bits));
        if *self.cached & (1 << slot) != 0 && self.negative[slot] == packed {
            return None;
        }
        Some(Anchor::new(width, packed))
    }

    fn remember(&mut self, anchor: &Anchor) {
        let slot = anchor.width - 1;
        self.negative[slot] = *anchor.packed;
        *self.cached |= 1 << slot;
    }
}

struct BytePosition<'a> {
    input: &'a [u8],
    end: usize,
    mode: Mode,
    anchor: &'a Anchor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Raw,
    Forms { decoded: bool, strict: bool },
}

impl Mode {
    fn permits(self, recipe: Recipe, part: &Part, root: &Root) -> bool {
        match self {
            Self::Raw => recipe == Recipe::Literal && part.len() == root.len(),
            Self::Forms {
                decoded: true,
                strict: false,
            } => recipe != Recipe::Literal || spelling::base64_len(part.len()) >= 8,
            Self::Forms { .. } => true,
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "sdk-matcher.md specifies ASCII folding for credential lanes"
    )]
    fn matches(
        self,
        input: &[u8],
        span: Range<usize>,
        recipe: Recipe,
        source_len: usize,
        source: impl Fn(usize) -> u8,
        work: &mut usize,
    ) -> Option<bool> {
        let lane = recipe.lane();
        let mut standard = true;
        let mut url = true;
        for (index, &observed) in input[span.clone()].iter().enumerate() {
            debit(work)?;
            let expected = recipe.byte(source_len, index, &source);
            match (self, lane) {
                (Self::Raw, _) if expected != observed => return Some(false),
                (Self::Forms { .. }, Lane::Folded) if !expected.eq_ignore_ascii_case(&observed) => {
                    return Some(false);
                }
                (_, Lane::Base64) => {
                    standard &= expected == observed;
                    let alternate = match expected {
                        b'+' => b'-',
                        b'/' => b'_',
                        other => other,
                    };
                    url &= alternate == observed;
                    if !standard && !url {
                        return Some(false);
                    }
                }
                _ => {}
            }
        }
        if matches!(self, Self::Forms { strict: true, .. }) {
            return Some(true);
        }
        Some(match recipe {
            Recipe::Hex if span.len() < 7 => bounded(input, span, b""),
            Recipe::Padded | Recipe::Unpadded if span.len() < 8 => {
                (standard && bounded(input, span.clone(), b"+/"))
                    || (url && bounded(input, span, b"-_"))
            }
            _ => true,
        })
    }
}

fn bounded(input: &[u8], span: Range<usize>, symbols: &[u8]) -> bool {
    let left = span.start.checked_sub(1).and_then(|i| input.get(i));
    let right = input.get(span.end);
    [left, right]
        .into_iter()
        .flatten()
        .all(|byte| !byte.is_ascii_alphanumeric() && !symbols.contains(byte))
}

fn debit(work: &mut usize) -> Option<()> {
    *work = work.checked_sub(1)?;
    Some(())
}

#[derive(Default)]
struct Spans(Vec<Range<usize>>);

impl Spans {
    fn push(&mut self, mut span: Range<usize>, work: &mut usize) -> Option<()> {
        debit(work)?;
        while let Some(last) = self.0.last().filter(|last| span.start < last.end) {
            debit(work)?;
            span.start = span.start.min(last.start);
            self.0.pop();
        }
        if self.0.len() == MAX_SPANS {
            *work = 0;
            return None;
        }
        self.0.push(span);
        Some(())
    }
}
