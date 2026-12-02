terraform {
  required_providers {
    forest = {
      source = "understory-io/forest"
    }
  }
}

# server and token default to FOREST_SERVER and FOREST_TOKEN.
provider "forest" {
  server       = "https://api.forest.understory.sh"
  organisation = "understory"
}
