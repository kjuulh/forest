# Member management needs a user token (an admin's personal access token);
# app tokens cannot manage members.
resource "forest_organisation_member" "alice" {
  username = "alice"
  role     = "member"
}
