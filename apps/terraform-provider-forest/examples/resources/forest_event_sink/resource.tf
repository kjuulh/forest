resource "forest_event_sink" "dash0" {
  name = "dash0"

  # A sink kind your Forest operator offers the organisation.
  sink = "dash0"

  # The NAME of an organisation secret, never its value.
  credential = forest_organisation_secret.dash0.name

  # Empty lists send everything; "deployment.*" matches every deployment event.
  projects     = []
  environments = []
  event_types  = ["deployment.*"]

  # Start from Forage's default Dash0 mapping and preview it there.
  mapping = file("${path.module}/dash0.rhai")
  enabled = true
}
