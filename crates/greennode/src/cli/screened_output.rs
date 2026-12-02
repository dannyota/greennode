use greennode_sdk::ResponseOutputBudget;
use std::{
    cell::{Cell, RefCell},
    io::{self, Write},
};

const OUTPUT_CAP: usize = 64 << 20;
pub(super) const WRITE_SUCCEEDED: &[u8] =
    b"{\"error\":{\"code\":\"RequestFailed\",\"message\":\"write succeeded; do not retry\"}}\n";
const WITHHELD: &[u8] =
    b"{\"error\":{\"code\":\"OutputWithheld\",\"message\":\"Command output withheld. Check the operation outcome before retrying.\"}}\n";

pub(super) struct Budget {
    work: ResponseOutputBudget,
    remaining: Cell<usize>,
    exhausted: Cell<bool>,
    outcome: RefCell<Outcome>,
}

#[derive(Default)]
struct Outcome {
    completed: bool,
    refusal: Option<Vec<u8>>,
}

tokio::task_local! {
    static RENDER_BUDGET: ResponseOutputBudget;
    static OUTCOME: RefCell<Outcome>;
}

pub(crate) fn mark_operation_completed() {
    let _ = OUTCOME.try_with(|outcome| outcome.borrow_mut().completed = true);
}

pub(super) fn report_refusal(stderr: &mut dyn Write, envelope: &super::errors::Envelope<'_>) {
    let mut buffer = Vec::new();
    if !envelope.code.is_empty() && !envelope.message.is_empty() {
        super::errors::write_error(&mut buffer, envelope);
    }
    if OUTCOME
        .try_with(|outcome| {
            outcome.borrow_mut().refusal = Some(std::mem::take(&mut buffer));
        })
        .is_err()
        && !buffer.is_empty()
        && !ResponseOutputBudget::new().refusal_diagnostic_reflects(&buffer)
    {
        let _ = stderr.write_all(&buffer);
    }
}

pub(super) fn render_work(units: usize) -> Result<(), crate::cli::render::Error> {
    if RENDER_BUDGET
        .try_with(|budget| budget.charge_render(units))
        .unwrap_or(true)
    {
        Ok(())
    } else {
        Err(crate::cli::render::Error::TableLimit)
    }
}

pub(super) fn render_input(bytes: usize) -> Result<(), crate::cli::render::Error> {
    if !RENDER_BUDGET
        .try_with(|budget| budget.credit_render_input(bytes))
        .unwrap_or(true)
    {
        return Err(crate::cli::render::Error::TableLimit);
    }
    render_work(bytes.saturating_add(1))
}

impl Budget {
    pub(super) fn new() -> Self {
        Self {
            work: ResponseOutputBudget::new(),
            remaining: Cell::new(OUTPUT_CAP - WRITE_SUCCEEDED.len()),
            exhausted: Cell::new(false),
            outcome: RefCell::default(),
        }
    }

    pub(super) async fn rendering<T>(&self, render: impl std::future::Future<Output = T>) -> T {
        RENDER_BUDGET
            .scope(
                self.work.clone(),
                OUTCOME.scope(RefCell::default(), async {
                    let result = render.await;
                    OUTCOME.with(|outcome| self.outcome.replace(outcome.take()));
                    result
                }),
            )
            .await
    }

    #[cfg(test)]
    fn with_render_scope<T>(&self, render: impl FnOnce() -> T) -> T {
        RENDER_BUDGET.sync_scope(self.work.clone(), render)
    }
}

pub(super) struct Stream<'a> {
    bytes: Vec<u8>,
    budget: &'a Budget,
}

impl<'a> Stream<'a> {
    pub(super) fn new(budget: &'a Budget) -> Self {
        Self {
            bytes: Vec::new(),
            budget,
        }
    }
}

impl Write for Stream<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let Some(remaining) = self
            .budget
            .remaining
            .get()
            .checked_sub(bytes.len())
            .filter(|_| !self.budget.exhausted.get())
        else {
            self.budget.exhausted.set(true);
            return Err(io::Error::other("command output exceeds limit"));
        };
        if !self.budget.work.add_chunk(bytes.len()) {
            self.budget.exhausted.set(true);
            return Err(io::Error::other("command output exceeds work allowance"));
        }
        self.budget.remaining.set(remaining);
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn publish(
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    output: Stream<'_>,
    mut diagnostics: Stream<'_>,
    status: u8,
    confirmed_output_failure: Option<&[u8]>,
) -> u8 {
    if !output.budget.work.close_admission() {
        return 1;
    }
    let outcome = output.budget.outcome.borrow();
    if let Some(refusal) = &outcome.refusal {
        if !refusal.is_empty() && !output.budget.work.refusal_diagnostic_reflects(refusal) {
            let _ = stderr.write_all(refusal);
        }
        return 1;
    }
    let withheld_approved =
        output.budget.work.add_chunk(WITHHELD.len()) && !output.budget.work.reflects(&[WITHHELD]);
    if output.budget.exhausted.get()
        || diagnostics.budget.exhausted.get()
        || output
            .budget
            .work
            .reflects(&[&output.bytes, &diagnostics.bytes])
    {
        let recovery = ResponseOutputBudget::new();
        let completed = confirmed_output_failure.filter(|line| {
            outcome.completed && recovery.add_chunk(line.len()) && !recovery.reflects(&[line])
        });
        if let Some(line) = completed.or(withheld_approved.then_some(WITHHELD)) {
            let _ = stderr.write_all(line);
        }
        return 1;
    }
    let output = stdout.write_all(&output.bytes);
    if output.is_err()
        && status == 0
        && let Some(message) = confirmed_output_failure
    {
        let original = diagnostics.bytes.len();
        if diagnostics.budget.work.add_chunk(message.len()) {
            diagnostics.bytes.extend_from_slice(message);
            if diagnostics.budget.work.reflects(&[&diagnostics.bytes]) {
                diagnostics.bytes.truncate(original);
            }
        }
    }
    let diagnostics = stderr.write_all(&diagnostics.bytes);
    if output.is_err() || diagnostics.is_err() {
        return 1;
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combined_output_limit_withholds_both_streams() {
        let budget = Budget {
            work: ResponseOutputBudget::new(),
            remaining: Cell::new(12),
            exhausted: Cell::new(false),
            outcome: RefCell::default(),
        };
        let (mut output, mut diagnostics) = (Stream::new(&budget), Stream::new(&budget));
        output.write_all(b"some output").unwrap();
        assert!(diagnostics.write_all(b"too much").is_err());
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        assert_eq!(
            publish(&mut stdout, &mut stderr, output, diagnostics, 0, None),
            1
        );
        assert!(stdout.is_empty());
        assert_eq!(stderr, WITHHELD);
    }

    #[test]
    fn confirmed_write_recovers_when_regular_output_budget_is_full() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let budget = Budget {
            work: ResponseOutputBudget::new(),
            remaining: Cell::new(1),
            exhausted: Cell::new(false),
            outcome: RefCell::default(),
        };
        let mut output = Stream::new(&budget);
        output.write_all(b"x").unwrap();
        let diagnostics = Stream::new(&budget);
        let mut stderr = Vec::new();
        assert_eq!(
            publish(
                &mut Broken,
                &mut stderr,
                output,
                diagnostics,
                0,
                Some(WRITE_SUCCEEDED)
            ),
            1
        );
        assert_eq!(stderr, WRITE_SUCCEEDED);
    }

    #[tokio::test]
    async fn combined_cap_publishes_stdout_and_diagnostics_with_full_index() {
        greennode_sdk::testing::matcher_fixture_scope(async {
            struct Count {
                byte: u8,
                seen: usize,
            }
            impl Write for Count {
                fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
                    assert!(chunk.iter().all(|&byte| byte == self.byte));
                    self.seen += chunk.len();
                    Ok(chunk.len())
                }
                fn flush(&mut self) -> io::Result<()> {
                    Ok(())
                }
            }
            let budget = Budget::new();
            let available = budget.remaining.get();
            let (mut output, mut diagnostics) = (Stream::new(&budget), Stream::new(&budget));
            let chunk = [b'!'; 64 << 10];
            for _ in 0..(available - 1) / chunk.len() {
                output.write_all(&chunk).unwrap();
            }
            output
                .write_all(&chunk[..(available - 1) % chunk.len()])
                .unwrap();
            diagnostics.write_all(b"?").unwrap();
            let mut stdout = Count {
                byte: b'!',
                seen: 0,
            };
            let mut stderr = Count {
                byte: b'?',
                seen: 0,
            };
            assert_eq!(
                publish(&mut stdout, &mut stderr, output, diagnostics, 7, None),
                7
            );
            assert_eq!(stdout.seen, available - 1);
            assert_eq!(stderr.seen, 1);
        })
        .await;
    }

    #[tokio::test]
    async fn received_refusal_discards_previously_buffered_output_and_fallback() {
        let budget = Budget::new();
        let (mut output, mut diagnostics) = (Stream::new(&budget), Stream::new(&budget));
        output.write_all(b"previously approved result").unwrap();
        diagnostics
            .write_all(b"previously approved diagnostic")
            .unwrap();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = greennode_sdk::testing::received_refusal_fixture(async {
            publish(
                &mut stdout,
                &mut stderr,
                output,
                diagnostics,
                0,
                Some(WRITE_SUCCEEDED),
            )
        })
        .await;
        assert_eq!(code, 1);
        assert!(stdout.is_empty());
        assert!(stderr.is_empty());
    }

    #[test]
    fn exhausted_render_budget_refuses_a_table_before_writing() {
        let budget = Budget::new();
        let value =
            crate::cli::render::project(&serde_json::json!({"Items":[{"Name":"ordinary"}]}))
                .unwrap();
        let view = crate::cli::render::TableView {
            columns: &["Name"],
            show_empty_headers: true,
        };
        let mut stream = Stream::new(&budget);
        assert!(!budget.work.charge_render(1 << 30));
        let result = budget.with_render_scope(|| {
            crate::cli::render::write_projected_table(&mut stream, &value, view)
        });
        assert!(matches!(result, Err(crate::cli::render::Error::TableLimit)));
        assert!(stream.bytes.is_empty());
    }

    #[tokio::test]
    async fn authenticated_projection_conversion_and_text_stop_on_exhaustion() {
        use crate::cli::render;
        let value = serde_json::json!({"Items":[{"Name":"ordinary"}]});
        let projected = render::project(&value).unwrap();
        let query_value = projected.for_query().unwrap();
        greennode_sdk::testing::matcher_fixture_scope(async {
            let budget = Budget::new();
            assert!(!budget.work.charge_render(1 << 30));
            budget
                .rendering(async {
                    assert!(render::project(&value).is_err());
                    assert!(projected.for_query().is_err());
                    let mut output = Stream::new(&budget);
                    assert!(matches!(
                        render::write_text(&mut output, &query_value),
                        Err(render::Error::TableLimit)
                    ));
                    assert!(output.bytes.is_empty());
                })
                .await;
        })
        .await;
    }

    #[tokio::test]
    async fn authenticated_json_projection_accepts_uneven_map_keys() {
        use crate::cli::render;
        use serde::ser::SerializeMap;
        use std::collections::BTreeMap;

        struct Reversed<'a>(&'a BTreeMap<String, u32>);

        impl serde::Serialize for Reversed<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(Some(self.0.len()))?;
                for (key, value) in self.0.iter().rev() {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }

        let mut values: BTreeMap<_, _> = (0..127).map(|i| (format!("row-{i:03}"), i)).collect();
        values.insert("q".repeat(4096), 127);
        let mut expected = serde_json::to_vec_pretty(&values).unwrap();
        expected.push(b'\n');
        for reverse in [false, true] {
            greennode_sdk::testing::matcher_fixture_scope(async {
                let budget = Budget::new();
                let mut output = Stream::new(&budget);
                let diagnostics = Stream::new(&budget);
                budget
                    .rendering(async {
                        let projected = if reverse {
                            render::project(&Reversed(&values))
                        } else {
                            render::project(&values)
                        }
                        .unwrap();
                        render::write_json(&mut output, &projected).unwrap();
                    })
                    .await;
                let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
                assert_eq!(
                    publish(&mut stdout, &mut stderr, output, diagnostics, 0, None),
                    0
                );
                assert!(stderr.is_empty());
                assert!(stdout == expected);
            })
            .await;
        }
    }
}
