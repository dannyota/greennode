use super::*;

pub(super) fn identified<T>(row: T, id: &str, identity: impl FnOnce(&T) -> &str) -> Result<T, ()> {
    if identity(&row) != id {
        return Err(());
    }
    Ok(row)
}

pub(super) fn vpc_output(raw: &str, id: &str) -> Result<Vpc, ()> {
    let fields = exact(raw, VPC)?;
    if let Some(zone) = fields.raw("zone")?.filter(|value| value.get() != "null") {
        exact(zone.get(), ZONE)?;
    }
    let mut row: Vpc = identified(decode(raw)?, id, |row: &Vpc| &row.uuid)?;
    row.zone.ip_ranges.get_or_insert_default();
    Ok(row)
}
