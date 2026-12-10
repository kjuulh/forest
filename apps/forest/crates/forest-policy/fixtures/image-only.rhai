if release.plan == () {
    return require_human("no plan to judge");
}
if release.plan.has_destroy {
    return require_human("the plan deletes resources");
}
if release.plan.image_only {
    approve("only container or function images change")
} else {
    require_human("the plan changes more than images")
}
