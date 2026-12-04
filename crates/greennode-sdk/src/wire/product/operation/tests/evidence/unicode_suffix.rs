use super::*;

#[tokio::test]
async fn unicode_folded_identifier_suffix_screens_short_encodings() {
    let bodies = [
        r#"{"idſ":"pre6A6B6Cpost"}"#.as_bytes(),
        br#"{"ids":"pre6A6B6Cpost"}"#.as_slice(),
        r#"{"idß":"pre6A6B6Cpost"}"#.as_bytes(),
        r#"{"uuıd":"pre6A6B6Cpost"}"#.as_bytes(),
    ];
    let server = Server::start(bodies.map(|body| response("200 OK", body)).into());
    let mut op = declaration();
    op.reflection = crate::wire::product::operation::Reflection::Refuse;
    let empty = crate::wire::product::guard::SourceSet::default();
    let options = Options::with_sources(&empty);
    let mut refused = Vec::new();
    for _ in bodies {
        refused.push(
            call_evidence(&server, &op, &options, "one", "jkl", &mut Evidence::new())
                .await
                .is_err(),
        );
    }
    assert_eq!(refused, [true, true, false, false]);
}
