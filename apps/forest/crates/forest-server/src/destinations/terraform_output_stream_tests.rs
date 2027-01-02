//! Multi-line values, streamed lines and stored log blocks.

use super::*;

#[test]
fn a_stream_is_filtered_a_line_at_a_time() {
    let mut values = OutputValues::default();
    let shown: Vec<_> = [
        "Outputs:",
        "",
        "token = \"SECRET\"",
        "list = [",
        "  \"SECRET\",",
        "]",
    ]
    .into_iter()
    .flat_map(|line| {
        values
            .line(line)
            .map(|line| line.into_owned())
            .collect::<Vec<_>>()
    })
    .collect();
    assert_eq!(
        shown,
        [
            "Outputs:",
            "",
            "token = (value hidden)",
            "list = (value hidden)"
        ]
    );
}

#[test]
fn a_multi_line_value_ends_only_at_its_own_marker() {
    let apply = "Outputs:\n\ntoken = <<EOT\nfirst\nEOT,\n  EOT\nSECRET\nEOT\nnext = \"SECRET\"\n";
    assert_eq!(
        hide(apply),
        "Outputs:\n\ntoken = (value hidden)\nnext = (value hidden)\n"
    );
}

/// Rendered by OpenTofu 1.13 from values holding its own markers.
const MARKERS: &str = r#"Outputs:

m = {
  <<-EOT
  k
  2
  EOT = <<-EOT_
  a
  EOT
  b
  EOT_
  "list" = [
    <<-EOT
    x
    y
    EOT,
  ]
}
token = <<EOT__
first
EOT
SECRET
EOT_
more
EOT__
z = "plain"
"#;

#[test]
fn opentofu_lengthens_the_marker_when_the_value_holds_it() {
    assert_eq!(
        hide(MARKERS),
        "Outputs:\n\nm = (value hidden)\ntoken = (value hidden)\nz = (value hidden)\n"
    );
}

#[test]
fn a_nested_multi_line_key_or_value_does_not_hide_the_outputs_after_it() {
    let apply = "Outputs:\n\nmap = {\n  <<-EOT\n  first\n  second\n  EOT = \"SECRET\"\n}\nnext = \"SECRET\"\nforest: done\n";
    assert_eq!(
        hide(apply),
        "Outputs:\n\nmap = (value hidden)\nnext = (value hidden)\nforest: done\n"
    );
}

#[test]
fn an_output_named_outside_ascii_is_still_hidden() {
    let apply = "Outputs:\n\nx\u{301} = \"SECRET\"\nnøgle = \"SECRET\"\n";
    assert!(!hide(apply).contains("SECRET"));
}
