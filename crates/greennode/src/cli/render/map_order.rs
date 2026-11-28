use std::cmp::Ordering;

use super::{Error, Node, render_work};

pub(super) fn sort(fields: &mut [(String, Node)]) -> Result<(), Error> {
    let mut ordered = true;
    for pair in fields.windows(2) {
        if compare(&pair[0].0, &pair[1].0)? == Ordering::Greater {
            ordered = false;
            break;
        }
    }
    if ordered {
        return Ok(());
    }

    let count = fields.len();
    let mut order = index_buffer(count)?;
    order.extend(0..count);
    let mut scratch = index_buffer(count)?;
    scratch.resize(count, 0);

    let mut width = 1usize;
    while width < count {
        let stride = width.saturating_mul(2);
        for (run, output) in order.chunks(stride).zip(scratch.chunks_mut(stride)) {
            let (left, right) = run.split_at(width.min(run.len()));
            merge(fields, left, right, output)?;
        }
        std::mem::swap(&mut order, &mut scratch);
        width = stride;
    }
    for (destination, origin) in order.into_iter().enumerate() {
        render_work(1)?;
        scratch[origin] = destination;
    }
    for origin in 0..count {
        render_work(1)?;
        while origin != scratch[origin] {
            render_work(1)?;
            let destination = scratch[origin];
            scratch.swap(origin, destination);
            fields.swap(origin, destination);
        }
    }
    Ok(())
}

fn index_buffer(len: usize) -> Result<Vec<usize>, Error> {
    render_work(len)?;
    let mut indices = Vec::new();
    indices
        .try_reserve_exact(len)
        .map_err(|_| Error::TableLimit)?;
    Ok(indices)
}

fn merge(
    fields: &[(String, Node)],
    left: &[usize],
    right: &[usize],
    output: &mut [usize],
) -> Result<(), Error> {
    let mut left = left.iter().copied().peekable();
    let mut right = right.iter().copied().peekable();
    for slot in output {
        render_work(1)?;
        let next = match (left.peek(), right.peek()) {
            (Some(&a), Some(&b)) => {
                if compare(&fields[a].0, &fields[b].0)? == Ordering::Greater {
                    right.next()
                } else {
                    left.next()
                }
            }
            (Some(_), None) => left.next(),
            (None, _) => right.next(),
        };
        *slot = next.ok_or(Error::TableLimit)?;
    }
    Ok(())
}

fn compare(left: &str, right: &str) -> Result<Ordering, Error> {
    render_work(1)?;
    for (a, b) in left.bytes().zip(right.bytes()) {
        render_work(1)?;
        let order = a.cmp(&b);
        if order != Ordering::Equal {
            return Ok(order);
        }
    }
    Ok(left.len().cmp(&right.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_keys_keep_their_original_order() {
        let mut fields = [
            ("b".into(), Node::Bool(true)),
            ("a".into(), Node::Null),
            ("b".into(), Node::Bool(false)),
        ];
        sort(&mut fields).unwrap();
        assert_eq!(
            fields.each_ref().map(|(key, _)| key.as_str()),
            ["a", "b", "b"]
        );
        assert!(matches!(fields[1].1, Node::Bool(true)));
        assert!(matches!(fields[2].1, Node::Bool(false)));
    }
}
