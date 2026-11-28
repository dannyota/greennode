#![cfg(feature = "test-support")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use greennode_sdk::testing::{
    MatcherValues, matcher_and_manifest_allocation_bound, matcher_index_allocation_bound,
};

struct CountingAllocator;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[derive(Clone, Copy, Default)]
struct Sample {
    live: usize,
    peak: usize,
    invalid: bool,
}

thread_local! {
    static SAMPLE: Cell<Option<Sample>> = const { Cell::new(None) };
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let allocation = unsafe { System.alloc(layout) };
        if !allocation.is_null() {
            let _ = SAMPLE.try_with(|sample| {
                if let Some(mut measuring) = sample.get() {
                    if let Some(live) = measuring.live.checked_add(layout.size()) {
                        measuring.live = live;
                        measuring.peak = measuring.peak.max(live);
                    } else {
                        measuring.invalid = true;
                    }
                    sample.set(Some(measuring));
                }
            });
        }
        allocation
    }

    unsafe fn dealloc(&self, allocation: *mut u8, layout: Layout) {
        let _ = SAMPLE.try_with(|sample| {
            if let Some(mut measuring) = sample.get() {
                if let Some(live) = measuring.live.checked_sub(layout.size()) {
                    measuring.live = live;
                } else {
                    measuring.invalid = true;
                }
                sample.set(Some(measuring));
            }
        });
        unsafe { System.dealloc(allocation, layout) };
    }
}

fn check_bound(name: &str, values: MatcherValues<'_>, limit: usize) {
    let sample = Cell::new(None);
    let bound = matcher_index_allocation_bound(
        values,
        0x4aaa_008f_143b_c02d,
        || SAMPLE.set(Some(Sample::default())),
        || sample.set(SAMPLE.take()),
    )
    .unwrap();
    let measured = sample.into_inner().unwrap();
    assert!(!measured.invalid, "{name}");
    assert_eq!(measured.live, 0, "{name}");
    println!(
        "{name} measured peak {}, computed B {bound}, design limit {limit}",
        measured.peak
    );
    assert!(
        measured.peak > 0 && measured.peak <= bound && bound <= limit,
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
}

#[test]
fn combined_matcher_and_manifest_peak_stays_within_the_design_bound() {
    let mut serial = 0;
    let raw = multiline_set(262_144, 256, &mut serial);
    let local = multiline_set(131_072, 256, &mut serial);
    let wire = (0..1024)
        .map(|i| format!(" {i:04x}{} ", "X".repeat(1018)))
        .collect::<Vec<_>>();
    let derived = data_encoding::BASE64.encode(local.concat().as_bytes());
    let sample = Cell::new(None);
    let (matcher, manifest) = matcher_and_manifest_allocation_bound(
        MatcherValues {
            raw: &raw,
            wire: &wire,
            local: &local,
            derived: &[derived],
        },
        0x4aaa_008f_143b_c02d,
        || SAMPLE.set(Some(Sample::default())),
        || sample.set(SAMPLE.take()),
    )
    .unwrap();
    let measured = sample.into_inner().unwrap();
    assert!(!measured.invalid);
    assert_eq!(measured.live, 0);
    assert!(manifest <= 1_335_296);
    assert!(measured.peak <= matcher + manifest && matcher + manifest <= 6_402_048);
    println!(
        "manifest plus matcher measured {}, B {matcher}, M {manifest}",
        measured.peak
    );
}
