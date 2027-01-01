use super::without_trailing_newline;

#[test]
fn one_trailing_newline_is_dropped() {
    assert_eq!(without_trailing_newline("abc\n".into()), "abc");
    assert_eq!(without_trailing_newline("abc\r\n".into()), "abc");
    assert_eq!(without_trailing_newline("abc\n\n".into()), "abc\n");
    assert_eq!(without_trailing_newline("abc".into()), "abc");
}
