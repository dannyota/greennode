use super::{Candidate, Index, Source};

#[derive(Clone, Copy)]
pub struct MatcherValues<'a> {
    pub raw: &'a [String],
    pub wire: &'a [String],
    pub local: &'a [String],
    pub derived: &'a [String],
}

pub fn matcher_index_allocation_bound(
    values: MatcherValues<'_>,
    seed: u64,
    start: impl FnOnce(),
    stop: impl FnOnce(),
) -> Option<usize> {
    let candidates = [values.raw, values.wire, values.local, values.derived]
        .into_iter()
        .zip(Source::ALL)
        .flat_map(|(values, source)| {
            values
                .iter()
                .map(move |value| Candidate::new(value, source))
        })
        .collect::<Vec<_>>();
    start();
    let bound = (|| {
        let mut state = seed;
        let mut index = Box::new(
            Index::with_entropy(|entropy| {
                for byte in entropy {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    *byte = state as u8;
                }
                Ok(())
            })
            .ok()?,
        );
        index.append(&candidates).ok()?;
        Some(index.bound())
    })();
    stop();
    bound
}

pub fn matcher_and_manifest_allocation_bound(
    values: MatcherValues<'_>,
    seed: u64,
    start: impl FnOnce(),
    stop: impl FnOnce(),
) -> Option<(usize, usize)> {
    use crate::wire::product::evidence::{SentCredentials, SigninManifest};
    let mut handoff = SentCredentials::default();
    for value in values.raw {
        handoff.record(&crate::Secret::new(value.as_str()));
    }
    for value in values.wire {
        handoff.record_wire(&crate::Secret::new(value.as_str()));
    }
    start();
    let measured = (|| {
        let manifest = SigninManifest::new(&handoff)?;
        let mut state = seed;
        let mut index = Box::new(
            Index::with_entropy(|entropy| {
                for byte in entropy {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    *byte = state as u8;
                }
                Ok(())
            })
            .ok()?,
        );
        let local = values
            .local
            .iter()
            .map(|value| Candidate::new(value, Source::Local));
        let derived = values
            .derived
            .iter()
            .map(|value| Candidate::new(value, Source::Derived));
        index
            .append_iter(manifest.candidates().chain(local).chain(derived))
            .ok()?;
        Some((index.bound(), manifest.bound()))
    })();
    stop();
    measured
}
