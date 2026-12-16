use super::{InputDescriptor, InputError, JsonChecks, ParsedOperationInput, merge_checked};
use clap::ArgMatches;

pub(crate) fn document_text(bytes: &[u8]) -> String {
    let mut text = String::new();
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        text.extend(std::iter::repeat_n(
            char::REPLACEMENT_CHARACTER,
            chunk.invalid().len(),
        ));
    }
    text
}

pub(crate) async fn merge_file<T: Send + 'static>(
    descriptor: &'static InputDescriptor<T>,
    matches: ArgMatches,
    json: String,
    project: Option<String>,
    checks: Option<JsonChecks>,
) -> Result<ParsedOperationInput<T>, InputError> {
    let merged = tokio::task::spawn_blocking(move || {
        let merge = || {
            merge_checked(
                descriptor,
                &matches,
                Some(&json),
                project.as_deref(),
                checks,
            )
        };
        #[cfg(any(test, feature = "test-support"))]
        {
            super::origin::capture(merge)
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            merge()
        }
    })
    .await
    .map_err(|_| InputError("--cli-input-json: cannot read file"))?;
    #[cfg(any(test, feature = "test-support"))]
    let merged = {
        let (result, captured) = merged;
        if result.is_ok() {
            super::origin::replay(captured);
        }
        result
    };
    merged
}
