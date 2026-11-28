use std::collections::BTreeMap;
use std::io::Write;

use super::value::{check_depth, convert, escape_write, rows, write_cell};
use super::{Error, Node, Projected, Value};
use crate::cli::screened_output::{render_input, render_work};

const BYTE_LIMIT: usize = 64 << 20;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderers_refuse_deep_tuple_variant_tree() {
        let mut value = Value::Null;
        for _ in 0..65 {
            value = Value::Object(BTreeMap::from([("Next".into(), Value::Array(vec![value]))]));
        }
        assert!(matches!(
            write_table(&mut Vec::new(), &value),
            Err(Error::DepthLimit)
        ));
        assert!(matches!(
            super::super::write_text(&mut Vec::new(), &value),
            Err(Error::DepthLimit)
        ));
    }

    #[test]
    fn preflight_borrows_headers() {
        let key = "header".repeat(10000);
        let mut sizes = BTreeMap::new();
        measure(&mut sizes, &key, &Value::Null, BYTE_LIMIT).unwrap();
        let stored = sizes.keys().next().unwrap();
        assert!(std::ptr::eq(stored.as_ptr(), key.as_ptr()));
    }

    #[test]
    fn preflight_refuses_large_escaped_cell() {
        let limit = 4 << 10;
        let input = Value::String("\0".repeat(limit / 2));
        assert!(matches!(
            measure_cell(&input, limit),
            Err(Error::TableLimit)
        ));
        assert!(matches!(
            write_table_with_columns(&mut Vec::new(), &input, None, limit),
            Err(Error::TableLimit)
        ));
    }
}

#[derive(Default)]
struct Counter {
    bytes: usize,
    width: usize,
    exceeded: bool,
    limit: usize,
}

struct CellBytes(Vec<u8>);

impl Write for CellBytes {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        render_work(data.len().saturating_add(1)).map_err(std::io::Error::other)?;
        self.0.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn cell_bytes(write: impl FnOnce(&mut CellBytes) -> Result<(), Error>) -> Result<String, Error> {
    let mut cell = CellBytes(Vec::new());
    write(&mut cell)?;
    render_work(cell.0.len())?;
    String::from_utf8(cell.0).map_err(|_| Error::Invalid("invalid UTF-8".into()))
}

impl Write for Counter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        render_work(data.len().saturating_add(1)).map_err(std::io::Error::other)?;
        let bytes = self
            .bytes
            .checked_add(data.len())
            .ok_or_else(|| std::io::Error::other("limit"))?;
        if bytes > self.limit {
            self.exceeded = true;
            return Err(std::io::Error::other("limit"));
        }
        let text = std::str::from_utf8(data).map_err(|_| std::io::Error::other("invalid UTF-8"))?;
        self.width = self
            .width
            .checked_add(text.chars().count())
            .ok_or_else(|| std::io::Error::other("limit"))?;
        self.bytes = bytes;
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn measure_cell(value: &Value, limit: usize) -> Result<(usize, usize), Error> {
    let mut counter = Counter {
        limit,
        ..Counter::default()
    };
    let result = write_cell(&mut counter, value);
    if counter.exceeded {
        return Err(Error::TableLimit);
    }
    result?;
    Ok((
        counter.width,
        counter
            .bytes
            .checked_sub(counter.width)
            .ok_or(Error::TableLimit)?,
    ))
}

fn measure<'a>(
    sizes: &mut BTreeMap<&'a str, (usize, usize)>,
    key: &'a str,
    value: &Value,
    limit: usize,
) -> Result<(), Error> {
    let mut header = Counter {
        limit,
        ..Counter::default()
    };
    let result = escape_write(&mut header, key);
    if header.exceeded {
        return Err(Error::TableLimit);
    }
    result?;
    let header_extra = header
        .bytes
        .checked_sub(header.width)
        .ok_or(Error::TableLimit)?;
    let (width, extra) = measure_cell(value, limit)?;
    let size = sizes.entry(key).or_insert((header.width, header_extra));
    size.0 = size.0.max(width);
    size.1 = size.1.max(extra);
    if sizes.len() > 100 {
        return Err(Error::TableLimit);
    }
    Ok(())
}

fn pad<W: Write>(w: &mut W, byte: u8, mut count: usize) -> Result<(), Error> {
    render_work(count)?;
    let bytes = [byte; 1024];
    while count > 0 {
        let size = count.min(bytes.len());
        w.write_all(&bytes[..size])?;
        count -= size;
    }
    Ok(())
}

fn border<W: Write>(w: &mut W, sizes: &[(&str, (usize, usize))]) -> Result<(), Error> {
    write!(w, "+")?;
    for (_, (width, _)) in sizes {
        let length = width.checked_add(2).ok_or(Error::TableLimit)?;
        pad(w, b'-', length)?;
        write!(w, "+")?;
    }
    writeln!(w)?;
    Ok(())
}

fn row<W: Write>(w: &mut W, cells: impl Iterator<Item = (String, usize)>) -> Result<(), Error> {
    write!(w, "|")?;
    for (text, width) in cells {
        render_work(text.len())?;
        let padding = width
            .checked_sub(text.chars().count())
            .ok_or(Error::TableLimit)?;
        write!(w, " {text}")?;
        pad(w, b' ', padding)?;
        write!(w, " |")?;
    }
    writeln!(w)?;
    Ok(())
}

pub fn write_table<W: Write>(w: &mut W, value: &Value) -> Result<(), Error> {
    credit_value(value, 0)?;
    write_table_with_columns(w, value, None, BYTE_LIMIT)
}

fn credit_value(value: &Value, depth: usize) -> Result<(), Error> {
    render_work(1)?;
    if depth >= super::MAX_DEPTH && matches!(value, Value::Array(_) | Value::Object(_)) {
        return Err(Error::DepthLimit);
    }
    match value {
        Value::String(text) => render_input(text.len()),
        Value::Array(items) => items
            .iter()
            .try_for_each(|item| credit_value(item, depth + 1)),
        Value::Object(fields) => fields.iter().try_for_each(|(key, value)| {
            render_input(key.len())?;
            credit_value(value, depth + 1)
        }),
        _ => Ok(()),
    }
}

fn credit_node(node: &Node) -> Result<(), Error> {
    render_work(1)?;
    match node {
        Node::String(text) | Node::Number(text) | Node::Raw(text) => render_input(text.len()),
        Node::Array(items) => items.iter().try_for_each(credit_node),
        Node::Object(fields) => fields.iter().try_for_each(|(key, value)| {
            render_input(key.len())?;
            credit_node(value)
        }),
        _ => Ok(()),
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TableView {
    pub(crate) columns: &'static [&'static str],
    pub(crate) show_empty_headers: bool,
}

pub(crate) fn write_projected_table<W: Write>(
    w: &mut W,
    projected: &Projected,
    view: TableView,
) -> Result<(), Error> {
    render_work(1)?;
    let mut source = &projected.0;
    if let Node::Object(fields) = source
        && let Some((_, items @ Node::Array(_))) = fields.iter().rfind(|(name, _)| name == "Items")
    {
        source = items;
    }
    credit_node(source)?;
    let project_row = |item: &Node| match item {
        Node::Object(fields) => Ok(Value::Object(
            fields
                .iter()
                .filter(|(name, _)| view.columns.contains(&name.as_str()))
                .map(|(name, value)| Ok((name.clone(), convert(value)?)))
                .collect::<Result<_, Error>>()?,
        )),
        _ => convert(item),
    };
    let value = match source {
        Node::Array(items) => {
            Value::Array(items.iter().map(project_row).collect::<Result<_, _>>()?)
        }
        item => project_row(item)?,
    };
    write_table_with_columns(w, &value, Some(view), BYTE_LIMIT)
}

fn write_table_with_columns<W: Write>(
    w: &mut W,
    value: &Value,
    view: Option<TableView>,
    limit: usize,
) -> Result<(), Error> {
    render_work(1)?;
    check_depth(value)?;
    let items = rows(value);
    let columns = view
        .filter(|view| view.show_empty_headers || !items.is_empty())
        .map(|view| view.columns);
    let mut sizes = BTreeMap::new();
    if let Some(columns) = columns {
        for key in columns {
            measure(&mut sizes, key, &Value::Null, limit)?;
        }
    }
    for item in items {
        render_work(1)?;
        match item {
            Value::Object(map) => {
                for (key, value) in map {
                    render_work(1)?;
                    if columns.is_none_or(|columns| columns.contains(&key.as_str())) {
                        measure(&mut sizes, key, value, limit)?;
                    }
                }
            }
            _ => measure(&mut sizes, "Value", item, limit)?,
        }
    }
    if sizes.is_empty() && items.is_empty() {
        measure(&mut sizes, "Value", &Value::Null, limit)?;
    }
    let count = items
        .len()
        .checked_mul(sizes.len())
        .ok_or(Error::TableLimit)?;
    if count > 1_000_000 {
        return Err(Error::TableLimit);
    }
    let mut row_bytes = sizes
        .len()
        .checked_mul(3)
        .and_then(|n| n.checked_add(2))
        .ok_or(Error::TableLimit)?;
    for (width, extra) in sizes.values() {
        row_bytes = row_bytes
            .checked_add(*width)
            .and_then(|n| n.checked_add(*extra))
            .ok_or(Error::TableLimit)?;
    }
    let projected = items
        .len()
        .checked_add(4)
        .and_then(|n| n.checked_mul(row_bytes))
        .ok_or(Error::TableLimit)?;
    if projected > limit {
        return Err(Error::TableLimit);
    }
    let sizes: Vec<_> = match columns {
        Some(columns) => columns
            .iter()
            .filter_map(|&key| sizes.get(key).map(|&size| (key, size)))
            .collect(),
        None => sizes.into_iter().collect(),
    };
    border(w, &sizes)?;
    let headers = sizes
        .iter()
        .map(|(key, (width, _))| {
            cell_bytes(|cell| escape_write(cell, key)).map(|text| (text, *width))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    row(w, headers.into_iter())?;
    border(w, &sizes)?;
    for item in items {
        let mut cells = Vec::new();
        for (key, (width, _)) in &sizes {
            render_work(1)?;
            let text = match item {
                Value::Object(map) => match map.get(*key) {
                    Some(v) => cell_bytes(|cell| write_cell(cell, v))?,
                    None => String::new(),
                },
                _ if *key == "Value" => cell_bytes(|cell| write_cell(cell, item))?,
                _ => String::new(),
            };
            cells.push((text, *width));
        }
        row(w, cells.into_iter())?;
    }
    border(w, &sizes)
}
