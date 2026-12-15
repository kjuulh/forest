* [Persistence](persistence.md) - How forest and forage store state - mire event sourcing by default, the few deliberate raw-table exceptions, and the PostgreSQL rules every table follows.
* [Layout](layout.md) - How forest's crates are layered - which crate holds what, which way a dependency may point, where a new feature goes, and the conformance tests that hold the layout while the old code moves.
* [Protected Terraform state storage](terraform-state-envelope-storage.md) - How Forest fences state publication, resolves lost acknowledgements and preserves exact object versions for recovery.
