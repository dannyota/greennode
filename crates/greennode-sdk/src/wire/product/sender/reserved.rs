use super::{Auth, Screen, send};
use zeroize::Zeroizing;

pub(super) type Exchange = (
    send::Reply,
    Screen,
    url::Url,
    super::super::response::ScanBudget,
    Option<Zeroizing<Vec<u8>>>,
);

pub(super) fn malformed_view(
    result: &mut Result<send::Reply, send::Error>,
    auth: Auth<'_>,
    op: &super::Operation<'_>,
) -> Option<Zeroizing<Vec<u8>>> {
    let Ok(reply) = result else { return None };
    if !op.consumes_json(matches!(auth, Auth::None), reply.status)
        || !crate::go_json::has_reserved_key(&reply.body)
    {
        return None;
    }
    let mut malformed = vec![b' '; reply.body.len()];
    *malformed.first_mut()? = b'{';
    Some(Zeroizing::new(std::mem::replace(
        &mut reply.body,
        malformed,
    )))
}
