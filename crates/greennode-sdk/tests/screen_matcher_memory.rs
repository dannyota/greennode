#![cfg(feature = "test-support")]

use std::cell::Cell;

use greennode_sdk::testing::{
    MatcherValues, matcher_and_manifest_allocation_bound, matcher_index_allocation_bound,
    measure_identifier_serialization, measure_trimmed_issuance,
};

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

fn profile<T>(run: impl FnOnce(&mut dyn FnMut(), &mut dyn FnMut()) -> T) -> (T, dhat::HeapStats) {
    let profiler = Cell::new(None);
    let stats = Cell::new(None);
    let result = run(
        &mut || {
            profiler.set(Some(
                dhat::Profiler::builder()
                    .testing()
                    .trim_backtraces(Some(4))
                    .build(),
            ))
        },
        &mut || {
            stats.set(Some(dhat::HeapStats::get()));
            drop(profiler.take());
        },
    );
    (result, stats.into_inner().unwrap())
}

fn check_bound(name: &str, values: MatcherValues<'_>, limit: usize) {
    let (bound, measured) = profile(|start, stop| {
        matcher_index_allocation_bound(values, 0x4aaa_008f_143b_c02d, start, stop)
    });
    let bound = bound.unwrap();
    assert_eq!(measured.curr_bytes, 0, "{name}");
    println!(
        "{name} measured peak {}, computed B {bound}, design limit {limit}",
        measured.max_bytes
    );
    assert!(
        measured.max_bytes > 0 && measured.max_bytes <= bound && bound <= limit,
        "{name}"
    );
}

fn multiline(len: usize, serial: &mut u32) -> String {
    use std::fmt::Write;
    let lines = (len + 1) / 9;
    let mut value = " ".repeat(len - (9 * lines - 1));
    for i in 0..lines {
        if i != 0 {
            value.push('\n');
        }
        write!(value, "{:08x}", *serial).unwrap();
        *serial += 1;
    }
    assert_eq!(value.len(), len);
    value
}

fn multiline_set(size: usize, count: usize, serial: &mut u32) -> Vec<String> {
    (0..count)
        .map(|i| {
            let len = if i + 1 == count { size - 17 * i } else { 17 };
            multiline(len, serial)
        })
        .collect()
}

#[test]
fn index_peak_fits_computed_layout_at_credential_limits() {
    let mut serial = 0;
    let raw = multiline(262_144, &mut serial);
    let payload = data_encoding::BASE64.encode(format!("user:{raw}").as_bytes());
    let header = format!("Basic {payload}");
    check_bound(
        "multiline Basic",
        MatcherValues {
            raw: &[raw],
            wire: &[payload, header],
            local: &[],
            derived: &[],
        },
        3_436_544,
    );

    let raw = multiline_set(262_144, 256, &mut serial);
    let local = multiline_set(131_072, 256, &mut serial);
    let wire = (0..1024)
        .map(|i| format!(" {i:04x}{} ", "X".repeat(1018)))
        .collect::<Vec<_>>();
    let source = local.concat();
    let derived = data_encoding::BASE64.encode(source.as_bytes());
    assert_eq!(derived.len(), 174_764);
    check_bound(
        "mixed caps",
        MatcherValues {
            raw: &raw,
            wire: &wire,
            local: &local,
            derived: &[derived],
        },
        5_066_752,
    );

    let raw = (0..256)
        .map(|i| format!("{}{i:08x}", "b".repeat(1016)))
        .collect::<Vec<_>>();
    let wire = raw
        .iter()
        .map(|value| format!("Bearer {value}"))
        .collect::<Vec<_>>();
    check_bound(
        "one-KiB bearers",
        MatcherValues {
            raw: &raw,
            wire: &wire,
            local: &[],
            derived: &[],
        },
        1_667_072,
    );
    trimmed_and_identifier_allocation_bounds();
    combined_matcher_and_manifest_peak_stays_within_the_design_bound();
}

fn combined_matcher_and_manifest_peak_stays_within_the_design_bound() {
    let mut serial = 0;
    let raw = multiline_set(262_144, 256, &mut serial);
    let local = multiline_set(131_072, 256, &mut serial);
    let wire = (0..1024)
        .map(|i| format!(" {i:04x}{} ", "X".repeat(1018)))
        .collect::<Vec<_>>();
    let derived = data_encoding::BASE64.encode(local.concat().as_bytes());
    let (bounds, measured) = profile(|start, stop| {
        matcher_and_manifest_allocation_bound(
            MatcherValues {
                raw: &raw,
                wire: &wire,
                local: &local,
                derived: &[derived],
            },
            0x4aaa_008f_143b_c02d,
            start,
            stop,
        )
    });
    let (matcher, manifest) = bounds.unwrap();
    assert_eq!(measured.curr_bytes, 0);
    assert!(manifest <= 1_335_296);
    assert!(measured.max_bytes <= matcher + manifest && matcher + manifest <= 6_402_048);
    println!(
        "manifest plus matcher measured {}, B {matcher}, M {manifest}",
        measured.max_bytes
    );
}

fn trimmed_and_identifier_allocation_bounds() {
    let (admitted, trimmed) = profile(|start, stop| measure_trimmed_issuance(start, stop));
    let (reflected, identifiers) =
        profile(|start, stop| measure_identifier_serialization(start, stop));
    println!(
        "refused trim peak {}, typed identifier total {}",
        trimmed.max_bytes, identifiers.total_bytes
    );
    assert!(!admitted);
    assert!(
        trimmed.max_bytes <= 64 << 10,
        "trim peak {}",
        trimmed.max_bytes
    );
    assert!(!reflected);
    assert!(
        identifiers.total_bytes <= 256 << 10,
        "identifier allocation {}",
        identifiers.total_bytes
    );
}
