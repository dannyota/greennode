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
    use crate::wire::product::evidence::{
        SentCredentials, SharedIndex, SigninManifest, Source as Role,
    };
    use crate::wire::product::response::BodyMatcher;

    let mut raw = SentCredentials::default();
    for value in values.raw {
        raw.record(&crate::Secret::new(value.as_str()));
    }
    for value in values.wire {
        raw.record_wire(&crate::Secret::new(value.as_str()));
    }
    let mut local = SentCredentials::default();
    for value in values.local {
        local.record_from(&crate::Secret::new(value.as_str()), Role::Redaction);
    }
    let mut derived = SentCredentials::default();
    for value in values.derived {
        derived.record_from(&crate::Secret::new(value.as_str()), Role::Derived);
    }
    start();
    let measured = (|| {
        let manifest = SigninManifest::new(&raw)?;
        let manifest_bound = manifest.bound();
        let exercise = |rollback| {
            let shared = SharedIndex::seeded_with(seed);
            let mut evidence = SentCredentials::default();
            shared.import(&manifest, &mut evidence)?;
            evidence.extend(&local);
            shared.admit(&evidence, false)?;
            if rollback {
                let before = shared.read(Index::bound)?;
                shared.fail_reservation(|| {});
                if shared.admit(&derived, false).is_some() || shared.read(Index::bound)? != before {
                    return None;
                }
            } else {
                shared.admit(&derived, false)?;
            }
            let filtered = evidence.transport_only();
            if BodyMatcher::new(&filtered, 8).reflects(b"!PUBLIC!", false) {
                return None;
            }
            shared.read(Index::bound)
        };
        let matcher_bound = exercise(false)?;
        exercise(true)?;
        Some((matcher_bound, manifest_bound))
    })();
    stop();
    measured
}

pub fn measure_trimmed_issuance(start: impl FnOnce(), stop: impl FnOnce()) -> bool {
    use crate::wire::product::evidence::Evidence;
    let key = crate::Secret::new(format!(" {} ", "!".repeat((8 << 20) - 2)));
    start();
    let admitted = Evidence::new().add_issued_with_trimmed(&key);
    stop();
    admitted
}

pub fn measure_identifier_serialization(start: impl FnOnce(), stop: impl FnOnce()) -> bool {
    use crate::wire::product::evidence::{Evidence, SentCredentials};
    #[derive(Clone, serde::Serialize)]
    struct Row {
        #[serde(serialize_with = "crate::wire::product::identifier::serialize")]
        id: &'static str,
    }
    let mut credentials = SentCredentials::default();
    for i in 0..256 {
        credentials.record(&crate::Secret::new(format!("synthetic-{i:03}-value")));
    }
    let evidence = Evidence::from_credentials(&credentials);
    assert!(credentials.prepare_matcher().is_some());
    let rows = vec![Row { id: "public" }; 1024];
    start();
    let reflected = evidence.serialized_output_reflects(&rows);
    stop();
    reflected
}
