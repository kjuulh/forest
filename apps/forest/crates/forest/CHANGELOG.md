# Changelog

## [0.3.26](https://github.com/understory-io/forest/compare/v0.3.25...v0.3.26) (2026-12-17)


### Features

* **forage:** highlight OpenTofu plan actions ([#624](https://github.com/understory-io/forest/issues/624)) ([423a4c6](https://github.com/understory-io/forest/commit/423a4c62d5e6bc7d72d62a4b2e201690e8e0cfd5))
* **forage:** highlight OpenTofu plan actions ([#624](https://github.com/understory-io/forest/issues/624)) ([#626](https://github.com/understory-io/forest/issues/626)) ([2f2240c](https://github.com/understory-io/forest/commit/2f2240c5c2ada20433af4cd316b44605458ceb72))
* **forage:** publish every project's releases on their pull request ([#582](https://github.com/understory-io/forest/issues/582)) ([fb49959](https://github.com/understory-io/forest/commit/fb499598d8418eb7394d433eac3641978549c5ae))
* **forage:** record commit, author and pull request details on GitHub-produced releases ([#579](https://github.com/understory-io/forest/issues/579)) ([bd61884](https://github.com/understory-io/forest/commit/bd61884c4ec60b1e86dd8a853dd005ac45f75ffc))
* **forage:** show a release on its commit as checks and deployments ([#596](https://github.com/understory-io/forest/issues/596)) ([1888173](https://github.com/understory-io/forest/commit/1888173d0d87a436b9953f549a5d78914ededadf))
* **forage:** show a signed pipeline image above the pull request plan ([#574](https://github.com/understory-io/forest/issues/574)) ([9e30c17](https://github.com/understory-io/forest/commit/9e30c1790387b96d2b6d7bfdafa1aaefe68e996e))
* **forest:** approve opted-in merge plans and publish a required preview check ([#617](https://github.com/understory-io/forest/issues/617)) ([d456a59](https://github.com/understory-io/forest/commit/d456a59d75d16cf0caec6dab4790654ec05b7d73))
* **forest:** let a destination name its own provider environment ([#572](https://github.com/understory-io/forest/issues/572)) ([5e9e128](https://github.com/understory-io/forest/commit/5e9e128b0dafbeaefc9f665ee4a8961bea8ce2d1))
* **release:** preview prepared component artifacts from CI ([#650](https://github.com/understory-io/forest/issues/650)) ([c3f2d62](https://github.com/understory-io/forest/commit/c3f2d62fa8b91a40540c9ec2d064536b55d8ebe2))
* **releases:** keep each stage's log apart and show the apply on the release page ([#587](https://github.com/understory-io/forest/issues/587)) ([789f4bc](https://github.com/understory-io/forest/commit/789f4bc4fef172d45ae7d6b8730755268fe266da))
* **releases:** plan proposed GitHub revisions without allowing deployment ([#562](https://github.com/understory-io/forest/issues/562)) ([36213b1](https://github.com/understory-io/forest/commit/36213b143b2bb1a80304ea2007016430c100cf92))
* **releases:** route GitHub pushes and proposals through ordinary annotations ([#592](https://github.com/understory-io/forest/issues/592)) ([f8c1c04](https://github.com/understory-io/forest/commit/f8c1c048d832942ada3cd089d53d46cd97758d68))
* **releases:** run PR previews in parallel, cancel queued releases, keep previews off the timeline ([#622](https://github.com/understory-io/forest/issues/622)) ([a3234a0](https://github.com/understory-io/forest/commit/a3234a00be63845315a22e7be1d23f699431f759))
* **terraform:** fetch modules normally on the normal and proposed paths ([#594](https://github.com/understory-io/forest/issues/594)) ([b639009](https://github.com/understory-io/forest/commit/b639009f7df1f6b0f90cfc12959ae00f8ad404fb))
* **terraform:** keep plan counts, and optionally the plan excerpt, for pull requests ([#584](https://github.com/understory-io/forest/issues/584)) ([8f30451](https://github.com/understory-io/forest/commit/8f3045106a57479352b1109035271d8889693820))
* **terraform:** publish native masked OpenTofu plans ([#616](https://github.com/understory-io/forest/issues/616)) ([ec52df5](https://github.com/understory-io/forest/commit/ec52df5b07d528de10d0857120e2a974d7c02121))
* **terraform:** resolve private inputs for normal plan and apply ([#571](https://github.com/understory-io/forest/issues/571)) ([4546f48](https://github.com/understory-io/forest/commit/4546f4837a5e4fd9ca42881b9f5cd76f698b7c0b))
* **terraform:** share binary deployment assets with annotate ([#581](https://github.com/understory-io/forest/issues/581)) ([95b42ad](https://github.com/understory-io/forest/commit/95b42ad951717fadc016c2c129645d4ffc68328c))
* **terraform:** show the plan excerpt on pull requests by default for GitHub sources ([#595](https://github.com/understory-io/forest/issues/595)) ([6f5b0db](https://github.com/understory-io/forest/commit/6f5b0dbdc0d0c6de709dffc03fecea320c56f5bf))


### Bug Fixes

* **forage:** annotate the complete tracked Terraform root ([#583](https://github.com/understory-io/forest/issues/583)) ([74b7362](https://github.com/understory-io/forest/commit/74b7362da0d643f5cfdac2c1a0cd6efe2e0e9401))
* **forage:** finish preview checks and link the exact Forest run ([#560](https://github.com/understory-io/forest/issues/560)) ([1fc703c](https://github.com/understory-io/forest/commit/1fc703c5557d6755b24a39e4622908f363777d38))
* **forage:** keep a release's check open while a stage is still moving ([#585](https://github.com/understory-io/forest/issues/585)) ([26dae32](https://github.com/understory-io/forest/commit/26dae3262bc20f171edf2b34922413ef5cfaa5d3))
* **forage:** keep the saved plan visible as the merged release progresses ([#570](https://github.com/understory-io/forest/issues/570)) ([c1383fe](https://github.com/understory-io/forest/commit/c1383feab1249cf441d79cfdd664c1160930619f))
* **forage:** release a branch tip whose push delivery was lost, and drain sources on shutdown ([#646](https://github.com/understory-io/forest/issues/646)) ([0f79eac](https://github.com/understory-io/forest/commit/0f79eacbf0389635fefd97c6493ee7afd8694bf3))
* **forage:** report required preview checks on the pull request head ([#620](https://github.com/understory-io/forest/issues/620)) ([5dae4ac](https://github.com/understory-io/forest/commit/5dae4ac03f525a5e0c18ffb667d4e5cb23374e31))
* **forage:** verify merges missing from GitHub’s commit index ([#621](https://github.com/understory-io/forest/issues/621)) ([d745569](https://github.com/understory-io/forest/commit/d7455696bd2e3e9dc5a1e715914cae82e62bb358))
* **forest:** retain the HubSpot release plan for PR review ([#568](https://github.com/understory-io/forest/issues/568)) ([726d3ca](https://github.com/understory-io/forest/commit/726d3ca1b6549d6f920c446367188ff6ec35dae6))
* **forest:** supersede a release that a newer release containing its commit overtook ([#645](https://github.com/understory-io/forest/issues/645)) ([2095a83](https://github.com/understory-io/forest/commit/2095a837801923caa0e855a82b0fd6d5cd64fbef))
* **metadata:** treat the plural of a describing word like the singular ([#604](https://github.com/understory-io/forest/issues/604)) ([ac8f928](https://github.com/understory-io/forest/commit/ac8f9280c670092f5bb8adc0f0a597738465a502))
* **preview:** report OpenTofu forget without counting destruction ([#608](https://github.com/understory-io/forest/issues/608)) ([7f38c1a](https://github.com/understory-io/forest/commit/7f38c1a6b30f003f120517d96aab2383ab2542ab))
* **releases:** previews survive state moves, re-run from the check, releases list slug/PR/commit ([#625](https://github.com/understory-io/forest/issues/625)) ([1c09c05](https://github.com/understory-io/forest/commit/1c09c0559a01baba9d863fba958d9f417762758f))
* **releases:** refresh GitHub proposals and plan new roots without state ([#605](https://github.com/understory-io/forest/issues/605)) ([508e319](https://github.com/understory-io/forest/commit/508e319dc3b93d2c91de45a1ffc3ae160fa72573))
* **terraform:** accept sensitive persistent private inputs ([#613](https://github.com/understory-io/forest/issues/613)) ([e889eb9](https://github.com/understory-io/forest/commit/e889eb955a25987e39125d0afaaa389ba8a16e80))
* **terraform:** hide root output values in plan output and release logs ([#577](https://github.com/understory-io/forest/issues/577)) ([42c6531](https://github.com/understory-io/forest/commit/42c65310c1930b2c888bd62ab4c114ab9b7099c1))
* **terraform:** let provider environment set GITHUB_APP_* names ([#598](https://github.com/understory-io/forest/issues/598)) ([aadc7ab](https://github.com/understory-io/forest/commit/aadc7ab77234baa4e09c459e80e19b04807de7d2))
* **terraform:** omit OpenTofu resource progress from release output ([#623](https://github.com/understory-io/forest/issues/623)) ([9ee5351](https://github.com/understory-io/forest/commit/9ee5351c7dd6e0f0ec22f8b4f67766ed8e528ac6))
* **terraform:** report OpenTofu's errors when a proposed plan fails ([#573](https://github.com/understory-io/forest/issues/573)) ([7405ca5](https://github.com/understory-io/forest/commit/7405ca56f5c1a750992941be98b13cf1e345e988))
* **terraform:** serialize shared provider cache initialization ([#632](https://github.com/understory-io/forest/issues/632)) ([bf339e3](https://github.com/understory-io/forest/commit/bf339e3553d3aadf1febc7885606274904ee7234))
* **terraform:** support a phase role for single-account roots ([#567](https://github.com/understory-io/forest/issues/567)) ([9aac3a6](https://github.com/understory-io/forest/commit/9aac3a61054abb45f712c128c198f10f6101ff3e))
* **terraform:** use destination policy for grants without reserving names ([#588](https://github.com/understory-io/forest/issues/588)) ([24f3222](https://github.com/understory-io/forest/commit/24f3222d120c47a6e0215079d05bb0b2b563a81f))


### Performance Improvements

* **terraform:** run plans with 64 concurrent resource operations ([#614](https://github.com/understory-io/forest/issues/614)) ([fd7e52e](https://github.com/understory-io/forest/commit/fd7e52eca4410482992767ce9aa4e016d200258b))

## [0.3.25](https://github.com/understory-io/forest/compare/v0.3.24...v0.3.25) (2026-12-16)


### Features

* **deploy:** reserve bootstrap and native routes on one worker ([#532](https://github.com/understory-io/forest/issues/532)) ([f7ed43e](https://github.com/understory-io/forest/commit/f7ed43ef236f41a256fb3cd8fa042030b44f81e0))
* execute a verified HubSpot PR plan against a disposable snapshot ([#527](https://github.com/understory-io/forest/issues/527)) ([b560884](https://github.com/understory-io/forest/commit/b560884b4684355f8c235fa57a09a83036ca6240))
* fence HubSpot PR preview snapshots and worker summaries ([#523](https://github.com/understory-io/forest/issues/523)) ([901e4b0](https://github.com/understory-io/forest/commit/901e4b0ad803a7a6bc0ee696f6d060c8b59b1c7b))
* **forage:** follow the merged HubSpot release on the original PR check and comment ([#540](https://github.com/understory-io/forest/issues/540)) ([c46ac6d](https://github.com/understory-io/forest/commit/c46ac6db2d5ffe5b9d673175bdd9b1a880f717a7))
* **forage:** lead PR previews with counts and fold OpenTofu changes and debug data ([#550](https://github.com/understory-io/forest/issues/550)) ([86fe9a4](https://github.com/understory-io/forest/commit/86fe9a4d0dd596d5c832212b12925be0cfbf4034))
* **forage:** normalize signed GitHub PR observation hints ([#506](https://github.com/understory-io/forest/issues/506)) ([8f423ca](https://github.com/understory-io/forest/commit/8f423ca74bcb9aee7af1a28e964644dfced24124))
* **forage:** preserve the PR head when resolving a confirmed GitHub merge ([#539](https://github.com/understory-io/forest/issues/539)) ([9f1183d](https://github.com/understory-io/forest/commit/9f1183de6c23a70762bafb4e3f753d7ed1998f0a))
* **forage:** read pinned base and candidate PR manifests ([#494](https://github.com/understory-io/forest/issues/494)) ([9f5a31d](https://github.com/understory-io/forest/commit/9f5a31d761e9ff3f4bc4d13106201640914f1049))
* **forest:** bind both bootstrap roots to separate manually approved saved plans ([#514](https://github.com/understory-io/forest/issues/514)) ([7f69e4f](https://github.com/understory-io/forest/commit/7f69e4ff168d4dae605068e8d2d6d3aeb1af1a3f))
* **forest:** commit exact release artifact inputs to a digest ([#504](https://github.com/understory-io/forest/issues/504)) ([524bfd9](https://github.com/understory-io/forest/commit/524bfd9cee4c0844a0f4bfe91b1a36095d30fcae))
* **forest:** fence AWS and IAM Core comparisons to fourteen reviewed plan roles ([#510](https://github.com/understory-io/forest/issues/510)) ([50b71f4](https://github.com/understory-io/forest/commit/50b71f458dd1e3979dc20750006d941bda946113))
* **forest:** mount verified native mirrors before the production worker starts ([#508](https://github.com/understory-io/forest/issues/508)) ([87cddc3](https://github.com/understory-io/forest/commit/87cddc3fe15d495e57cbfb9aeff1383a75497d63))
* **forest:** prepare five owner-fenced native parity routes ([#509](https://github.com/understory-io/forest/issues/509)) ([5943b4f](https://github.com/understory-io/forest/commit/5943b4f02535ffe8fcfc1cfcd3efdaff3f086c1d))
* **forest:** record GitHub PR observations on the durable event feed ([#507](https://github.com/understory-io/forest/issues/507)) ([eeb7f4b](https://github.com/understory-io/forest/commit/eeb7f4b321a5d7703cad66516491634d2821536a))
* **forest:** refresh GitHub Actions issuer keys off the request path ([#503](https://github.com/understory-io/forest/issues/503)) ([e89ef15](https://github.com/understory-io/forest/commit/e89ef159345ea0a303ae55fa4dcedbe9215ee5dd))
* **forest:** retain redacted OpenTofu resource changes for PR previews ([#542](https://github.com/understory-io/forest/issues/542)) ([2f38159](https://github.com/understory-io/forest/commit/2f38159403123bf2c6c5fa178c2b756ccdc117d8))
* **forest:** verify protected-push GitHub provenance identity ([#501](https://github.com/understory-io/forest/issues/501)) ([8fdf67f](https://github.com/understory-io/forest/commit/8fdf67fa3dadf87e172329e3caa370200a980214))
* pin the HubSpot PR plan source to the reviewed merge candidate ([#521](https://github.com/understory-io/forest/issues/521)) ([c01c68a](https://github.com/understory-io/forest/commit/c01c68a8d8dd430cbe77887003ab85ba5c1e1909))
* **preview:** admit one pinned HubSpot PR job ([#531](https://github.com/understory-io/forest/issues/531)) ([7f60105](https://github.com/understory-io/forest/commit/7f6010512d704151796c245988aa8d06e9b7f804))
* **preview:** run HubSpot PR plans on a plan-only pipeline ([d7f3c8d](https://github.com/understory-io/forest/commit/d7f3c8de82930661831b99a25f72106af1970b8d))
* publish validation-only PR previews from Forest events ([#511](https://github.com/understory-io/forest/issues/511)) ([4d95221](https://github.com/understory-io/forest/commit/4d95221007a7fe3ddcca41c88a18c6100ccda674))
* **terraform:** keep the exact bytes of pinned native ZIP inputs ([#512](https://github.com/understory-io/forest/issues/512)) ([9f4cd5f](https://github.com/understory-io/forest/commit/9f4cd5fc9a6c141ee64c2642f616a661473593f5))
* **terraform:** keep the six unmanaged Core dev objects out of parity ([#498](https://github.com/understory-io/forest/issues/498)) ([4d137d5](https://github.com/understory-io/forest/commit/4d137d52f5af633d235e68bfc4052ce26dd55d29))
* **terraform:** reserve terminal Stripe previews on the combined worker ([#538](https://github.com/understory-io/forest/issues/538)) ([7be50b3](https://github.com/understory-io/forest/commit/7be50b3f9d4f6bcba7e55905b9b1296f8152c239))
* **terraform:** validate prepared roots through a dedicated worker RPC ([#529](https://github.com/understory-io/forest/issues/529)) ([4c417a1](https://github.com/understory-io/forest/commit/4c417a13ca4a9d45166c241f7906606382225789))


### Bug Fixes

* **forest:** honor an empty backend override of a legacy workspace ([#517](https://github.com/understory-io/forest/issues/517)) ([fd5b876](https://github.com/understory-io/forest/commit/fd5b876eee4ea7b4d40db9e2cc0775a2ed3ebb8f))
* **native:** validate targeted bootstrap checks as reported by OpenTofu ([#536](https://github.com/understory-io/forest/issues/536)) ([e753c5c](https://github.com/understory-io/forest/commit/e753c5cebd26f189054fefb3deecdcceb7387c10))
* **policy:** evaluate releases with their recorded branch ([#543](https://github.com/understory-io/forest/issues/543)) ([973caa8](https://github.com/understory-io/forest/commit/973caa81a111462b0e848dfc9485182787f4be03))
* **preview:** treat a started pipeline trigger as started ([#535](https://github.com/understory-io/forest/issues/535)) ([53b0e7f](https://github.com/understory-io/forest/commit/53b0e7f27630231319272561574709d41dea8158))
* **releases:** commit project fields and preset resources together ([#497](https://github.com/understory-io/forest/issues/497)) ([74f9da3](https://github.com/understory-io/forest/commit/74f9da34dce2b9e03866758ef2a0a501cabdb802))
* **releases:** exclude another project’s destinations before matching selectors ([#492](https://github.com/understory-io/forest/issues/492)) ([10dc3f0](https://github.com/understory-io/forest/commit/10dc3f0f0c65a348d7813d57b23d12821b06de16))
* **secrets:** retain redacted store diagnostics in acceptance logs ([#526](https://github.com/understory-io/forest/issues/526)) ([d3814e1](https://github.com/understory-io/forest/commit/d3814e18a591edf4e70e887b779bf53da58b580c))
* **terraform:** accept and read back state documents up to 16 MiB ([#513](https://github.com/understory-io/forest/issues/513)) ([f81d9b5](https://github.com/understory-io/forest/commit/f81d9b5c42f4958a3a99bfbf9f18d459f3f40b59))
* **terraform:** bind reviewed operator seeds under the native preview lock ([#518](https://github.com/understory-io/forest/issues/518)) ([8dbb892](https://github.com/understory-io/forest/commit/8dbb8927ec557c890e57e65a9d81d0ae0f8d6bf0))
* **terraform:** read seed ownership from the locked release destination ([#525](https://github.com/understory-io/forest/issues/525)) ([08897d4](https://github.com/understory-io/forest/commit/08897d4bb23d89608783a61bce1aa9ca95a4b4af))
* **terraform:** recover only the exact terminal native preview lock ([#528](https://github.com/understory-io/forest/issues/528)) ([74b86cc](https://github.com/understory-io/forest/commit/74b86cc5c058be49ba396c8f3d92248e7b8d2d5f))
* **terraform:** run approved plaintext parity checks on normal Linux workers ([#493](https://github.com/understory-io/forest/issues/493)) ([9c53c00](https://github.com/understory-io/forest/commit/9c53c0007d423cde491f8cbd7053a564c1b0022b))

## [0.3.24](https://github.com/understory-io/forest/compare/v0.3.23...v0.3.24) (2026-12-15)


### Features

* **forage:** add inactive GitHub PR publication surface ([#482](https://github.com/understory-io/forest/issues/482)) ([2aee5f2](https://github.com/understory-io/forest/commit/2aee5f27ba14df71f74128fe007fcc44be061494))
* **forest:** explain pending trigger matches with the live matcher ([#486](https://github.com/understory-io/forest/issues/486)) ([f3df316](https://github.com/understory-io/forest/commit/f3df316124657b704aedacec403dcbcc00120efc))
* **forest:** fence PR publication revisions and delivery receipts ([#485](https://github.com/understory-io/forest/issues/485)) ([03c29ad](https://github.com/understory-io/forest/commit/03c29add23cab50d18f99c6c19f38de8399387c3))
* **forest:** reduce actual OpenTofu apply output to value-free counts ([#484](https://github.com/understory-io/forest/issues/484)) ([478a355](https://github.com/understory-io/forest/commit/478a35590ed42b14cb8a1b106bd620f035e37826))
* **terraform:** allow a cleared native reader to compare a frozen root without promotion ([#468](https://github.com/understory-io/forest/issues/468)) ([61acafc](https://github.com/understory-io/forest/commit/61acafc73f528b4704ed3b5e4ec52b79d02e4fb9))

## [0.3.23](https://github.com/understory-io/forest/compare/v0.3.22...v0.3.23) (2026-12-15)


### Features

* add value-free plan publication summaries ([#471](https://github.com/understory-io/forest/issues/471)) ([80e5cd9](https://github.com/understory-io/forest/commit/80e5cd9c319f1d92afe1f11a5f0b007e17fc5979))
* **cli:** prepare native OpenTofu roots without bundling independent projects ([#472](https://github.com/understory-io/forest/issues/472)) ([7ff30cc](https://github.com/understory-io/forest/commit/7ff30cca5ee5c9ecec3ae673541ea0f45ad56903))
* **cli:** require explicit environment selection for shared native roots ([#477](https://github.com/understory-io/forest/issues/477)) ([6ec1276](https://github.com/understory-io/forest/commit/6ec1276fabaf611f4ccc95ce11087ea2319421d3))
* **forest:** relay staged facts into mire through one shared outbox ([#467](https://github.com/understory-io/forest/issues/467)) ([1444aa0](https://github.com/understory-io/forest/commit/1444aa0a83497fbcbc4c0eccc38f9703b0a7853d))
* **releases:** enforce attested native routes at admission and dispatch ([#478](https://github.com/understory-io/forest/issues/478)) ([a8e72b8](https://github.com/understory-io/forest/commit/a8e72b8a97cd530538041e6733dd7bcccf2e338f))
* **releases:** manage projection settings at runtime ([#450](https://github.com/understory-io/forest/issues/450)) ([226dda1](https://github.com/understory-io/forest/commit/226dda18601b1e8c5646ca9ad570a3bdf32e25a8))
* ship a verified OpenTofu catalog for pinned Linux jobs ([#474](https://github.com/understory-io/forest/issues/474)) ([d833ee4](https://github.com/understory-io/forest/commit/d833ee4a4db60ccc336933184ebb266c912607ae))


### Bug Fixes

* **cli:** release show lists each destination once ([#431](https://github.com/understory-io/forest/issues/431)) ([32989d4](https://github.com/understory-io/forest/commit/32989d47d967be4a0f75be26cde53e77ec989e70))

## [0.3.22](https://github.com/understory-io/forest/compare/v0.3.21...v0.3.22) (2026-12-15)


### Features

* **cli:** list release attempts and select exact intent IDs ([#441](https://github.com/understory-io/forest/issues/441)) ([13d9535](https://github.com/understory-io/forest/commit/13d9535e0bc384911165b7d3e416b8ed9f3d560c))
* **forage:** DM a release's author when an approval is requested ([#429](https://github.com/understory-io/forest/issues/429)) ([c1c3d0f](https://github.com/understory-io/forest/commit/c1c3d0f9e0c1b24a10e8a7c7f11c0f218f9befaa))
* **forage:** follow approvals on a durable subscription ([#428](https://github.com/understory-io/forest/issues/428)) ([3282ff8](https://github.com/understory-io/forest/commit/3282ff8dd936e4f0cadc551392c6bf2c63dabcdd))
* **forage:** keep a long plan in a bounded box with its summary pinned on top ([#465](https://github.com/understory-io/forest/issues/465)) ([1ff234a](https://github.com/understory-io/forest/commit/1ff234aedcc3f885c3ab012d6c79cd4f1875fdd0))
* **forage:** read and write event sinks through Forest and move stored sinks there ([#400](https://github.com/understory-io/forest/issues/400)) ([4e602f0](https://github.com/understory-io/forest/commit/4e602f0715a06e254ef7878176737fe9fb13bc36))
* **forest-server:** a deploy waits for the release step a replica holds ([#403](https://github.com/understory-io/forest/issues/403)) ([f1de4ce](https://github.com/understory-io/forest/commit/f1de4ce29f2b7ec897e22c4707295041865c1155))
* **forest-server:** an interrupted release step is requeued and retried (release runners 3a) ([#406](https://github.com/understory-io/forest/issues/406)) ([df2d644](https://github.com/understory-io/forest/commit/df2d6443ce5f947861c7fa8f94bfe8bea08660e2))
* **forest-server:** event sinks are a Forest aggregate with a gRPC API ([#398](https://github.com/understory-io/forest/issues/398)) ([1751f24](https://github.com/understory-io/forest/commit/1751f248b3f00a6da97760bdd9f1bbc65f26a93b))
* **forest-server:** offered release jobs whose release left the queue are withdrawn (release runners 4a) ([#410](https://github.com/understory-io/forest/issues/410)) ([1320c55](https://github.com/understory-io/forest/commit/1320c55c38beea6cd977c1872dbf469e6577c2b7))
* **forest-server:** plan stages and approval policies name approvers ([#422](https://github.com/understory-io/forest/issues/422)) ([045d875](https://github.com/understory-io/forest/commit/045d87568c8eb4b28789826ac0f40b6599bd2f9b))
* **forest-server:** read approvals through ApprovalService ([#423](https://github.com/understory-io/forest/issues/423)) ([#426](https://github.com/understory-io/forest/issues/426)) ([b39aea5](https://github.com/understory-io/forest/commit/b39aea5d5e28183da99962e5abefac40a91c124d))
* **forest-server:** record approval DM deliveries in Forest ([#427](https://github.com/understory-io/forest/issues/427)) ([1d31eb5](https://github.com/understory-io/forest/commit/1d31eb531bf37784423e06bd665c29398beca56b))
* **forest-server:** record deploys waiting on approval policies as approvals ([#421](https://github.com/understory-io/forest/issues/421)) ([5a5d8ca](https://github.com/understory-io/forest/commit/5a5d8caf02149526b682053669b26899c08a27b2))
* **forest-server:** record plan approvals on a forest-approval stream ([#420](https://github.com/understory-io/forest/issues/420)) ([8d40370](https://github.com/understory-io/forest/commit/8d403701c4db836f4eeb014b9590bdb03d430dbe))
* **forest-server:** record refreshed state after each successful apply ([#414](https://github.com/understory-io/forest/issues/414)) ([8025a4f](https://github.com/understory-io/forest/commit/8025a4fd5ee3303f6fb07c16eccda147c6bbd7aa))
* **forest-server:** releases run as leased, fenced jobs behind FOREST_RELEASE_JOBS ([#404](https://github.com/understory-io/forest/issues/404)) ([70eef89](https://github.com/understory-io/forest/commit/70eef897a52f620d9a30002a2f8db50a34ba2a09))
* **forest:** pipeline list marks destroy plan stages ([#413](https://github.com/understory-io/forest/issues/413)) ([c3a12d2](https://github.com/understory-io/forest/commit/c3a12d2dcfbe4637c3046fe8871574d6b0f6d772))
* **forest:** release show takes an intent prefix, and lists without a TTY ([#412](https://github.com/understory-io/forest/issues/412)) ([9c865f5](https://github.com/understory-io/forest/commit/9c865f5dd77c5b9be0e2fae2eded3da8cd4505d6))
* **policy:** add a pipeline policy stage that records the route it would take ([#402](https://github.com/understory-io/forest/issues/402)) ([a834ebc](https://github.com/understory-io/forest/commit/a834ebc6a0d6304e268adadef51e3ea2a873549a))
* **policy:** decide a release from a redacted plan with a sandboxed Rhai policy ([#394](https://github.com/understory-io/forest/issues/394)) ([51fc132](https://github.com/understory-io/forest/commit/51fc13266d9bb44c061e7db5e536f80281cfa611))
* **policy:** evaluate a plan stage's approval policies in shadow mode ([#399](https://github.com/understory-io/forest/issues/399)) ([fb6906d](https://github.com/understory-io/forest/commit/fb6906dc18e537da57b1283af2da5057ba2cd424))
* **policy:** record a redacted plan for policies when a plan stage saves it ([#395](https://github.com/understory-io/forest/issues/395)) ([6948ee6](https://github.com/understory-io/forest/commit/6948ee6376b8c6f1d550d41d700a933b39c4e73d))
* **policy:** store org release-decision policies and test them locally ([#396](https://github.com/understory-io/forest/issues/396)) ([7578415](https://github.com/understory-io/forest/commit/75784159b2965873270197d7b117db90b348360a))
* **project:** show the immutable project UUID to organisation members ([#463](https://github.com/understory-io/forest/issues/463)) ([8ab2610](https://github.com/understory-io/forest/commit/8ab261030e999d3f9c3f4cac6fe90dc46a362985))
* **releases:** build fenced display projection in shadow ([#443](https://github.com/understory-io/forest/issues/443)) ([7ac32b9](https://github.com/understory-io/forest/commit/7ac32b911404ffab82a0b7ebc25c6a9a9c6e0066))
* **releases:** capture release display changes with source writes ([#442](https://github.com/understory-io/forest/issues/442)) ([542f655](https://github.com/understory-io/forest/commit/542f655ceefebaa6c71d35b2d2500326de191621))
* **releases:** read exact attempts without scanning project history ([#440](https://github.com/understory-io/forest/issues/440)) ([939ef6d](https://github.com/understory-io/forest/commit/939ef6dfc2af990d094c3872e79823b1a34b9108))
* **releases:** read projected intents and wait for committed display updates ([#444](https://github.com/understory-io/forest/issues/444)) ([bdf72f4](https://github.com/understory-io/forest/commit/bdf72f4c485281d8f0b4c69e5f1ecc8ab71d3e3c))
* **releases:** report projection readiness and shadow parity ([#449](https://github.com/understory-io/forest/issues/449)) ([f2aca16](https://github.com/understory-io/forest/commit/f2aca162888af15e3d82f3636be8e89dbd106240))
* **service-release:** check the image exists, and default to CLI v0.3.21 ([#411](https://github.com/understory-io/forest/issues/411)) ([990e786](https://github.com/understory-io/forest/commit/990e7869f682ba86aa9ce774e0fc11279f430bc6))
* **state:** add the nested two-key Terraform envelope codec ([#435](https://github.com/understory-io/forest/issues/435)) ([4f2f63f](https://github.com/understory-io/forest/commit/4f2f63f8f767f4ee545e6e41b1e258c026e47526))
* **state:** allow locking plans over a private operator origin without state writes ([#455](https://github.com/understory-io/forest/issues/455)) ([f0c8a7e](https://github.com/understory-io/forest/commit/f0c8a7ee7709f722c999f65c55d501adb6713d3c))
* **terraform-provider:** manage organisation event sinks as forest_event_sink ([#401](https://github.com/understory-io/forest/issues/401)) ([76e595d](https://github.com/understory-io/forest/commit/76e595de7171328b9fdc192f20d75d557f77cb58))
* **terraform:** select mirrored OpenTofu per project and environment ([#457](https://github.com/understory-io/forest/issues/457)) ([cf7901e](https://github.com/understory-io/forest/commit/cf7901e9144da31214a879e2ba991f7ba6551cd6))


### Bug Fixes

* **forage:** a secret-reference metadata row keeps the editor's columns and controls ([#462](https://github.com/understory-io/forest/issues/462)) ([950489b](https://github.com/understory-io/forest/commit/950489b782bf205964a03bbfaad17d243d91d173))
* **forage:** dark mode gives every palette shade a dark counterpart ([#451](https://github.com/understory-io/forest/issues/451)) ([d0db8b5](https://github.com/understory-io/forest/commit/d0db8b5e78e2442f2776f3b86ef3b6c0a9f75ab2))
* **forage:** metadata editor rows share one set of columns, so a hidden row's key no longer collapses ([#464](https://github.com/understory-io/forest/issues/464)) ([922773c](https://github.com/understory-io/forest/commit/922773c41fc08dd7fd1fe55621115f5d83e122ed))
* **forest-server:** a listener whose cursor read fails is refused, not started at 0 ([#417](https://github.com/understory-io/forest/issues/417)) ([745c1fe](https://github.com/understory-io/forest/commit/745c1fe1fa339c19f7df166e8534d0dc819099d1))
* **forest-server:** hold terraform roots to their committed lock file, per destination ([#425](https://github.com/understory-io/forest/issues/425)) ([cf4637b](https://github.com/understory-io/forest/commit/cf4637ba9ef6a7ebf5e8812805bc3889dbdd98f9))
* **releases:** batch retry history for intent state reads ([#437](https://github.com/understory-io/forest/issues/437)) ([dbf0a4c](https://github.com/understory-io/forest/commit/dbf0a4ca52695c74912ee4e37c7948933405faa7))
* **server:** time out database statements, lock waits and idle transactions ([#446](https://github.com/understory-io/forest/issues/446)) ([be67025](https://github.com/understory-io/forest/commit/be670253125e77715aa3a9721bdaa211c9c50c52))

## [0.3.21](https://github.com/understory-io/forest/compare/v0.3.20...v0.3.21) (2026-12-03)


### Features

* secret use policies, versions and metadata ([#390](https://github.com/understory-io/forest/issues/390)) ([3eaf0c3](https://github.com/understory-io/forest/commit/3eaf0c34dd87275fb582817e888d5f2c1c95fe22))


### Bug Fixes

* no plaintext credentials in Forage integration config or Flux git URLs ([#391](https://github.com/understory-io/forest/issues/391)) ([338e326](https://github.com/understory-io/forest/commit/338e3260f93265ce8b7d8841fbf2269dc1e0492e))

## [0.3.20](https://github.com/understory-io/forest/compare/v0.3.19...v0.3.20) (2026-12-02)


### Features

* integration events, org secret store, and Rhai-mapped event sinks (Dash0 first) ([#385](https://github.com/understory-io/forest/issues/385)) ([1afbde5](https://github.com/understory-io/forest/commit/1afbde57334feeb2239ea3ffe23b8cb7f9714c2f))
* secret references, forest secret CLI, and moving metadata into secrets ([#388](https://github.com/understory-io/forest/issues/388)) ([49ce857](https://github.com/understory-io/forest/commit/49ce8575d0e80d4e3131752f91e20d7853654ce5))
* **terraform-provider:** manage a Forest organisation with Terraform ([#387](https://github.com/understory-io/forest/issues/387)) ([707f896](https://github.com/understory-io/forest/commit/707f8961d47556c5e016f9ee6c2dfdbf8a7f9297))


### Bug Fixes

* **forage:** Google sign-in requires Google to have verified the email ([#383](https://github.com/understory-io/forest/issues/383)) ([6ed0be8](https://github.com/understory-io/forest/commit/6ed0be8783846d44c4e03dc23e6fbf15ff1ffa93))
* **forest-server:** Terraform sees no server environment; AWS identity comes from the destination ([#386](https://github.com/understory-io/forest/issues/386)) ([c7309e4](https://github.com/understory-io/forest/commit/c7309e4158a70d44b7278fb2f41f4c9c9732f7be))

## [0.3.19](https://github.com/understory-io/forest/compare/v0.3.18...v0.3.19) (2026-12-01)


### Features

* **forage:** a sedge page shell and project settings layout, matching base.html.jinja ([#347](https://github.com/understory-io/forest/issues/347)) ([36bdbcb](https://github.com/understory-io/forest/commit/36bdbcbef3c24d1308bc23f9e0828802059a30c7))
* **forage:** add forage-ui, typed sedge components for Forage pages ([#346](https://github.com/understory-io/forest/issues/346)) ([229013e](https://github.com/understory-io/forest/commit/229013e3c46b2112c896bae286277f59d1170158))
* **forage:** dashboard and project pages render with sedge ([#363](https://github.com/understory-io/forest/issues/363)) ([c69f5fc](https://github.com/understory-io/forest/commit/c69f5fce9b7d7785b6a69b416381bab5c6fd6787))
* **forage:** destinations pages render with sedge; their scripts are a file ([#362](https://github.com/understory-io/forest/issues/362)) ([5c81d20](https://github.com/understory-io/forest/commit/5c81d202bb5236bc2d8a89bfaf40f75a73ed336f))
* **forage:** navigation inside the Shell swaps pages with sedx ([#369](https://github.com/understory-io/forest/issues/369)) ([474f31a](https://github.com/understory-io/forest/commit/474f31a17aa9377493a821e77bef86c1044cf29c))
* **forage:** org settings and integrations pages render with sedge ([#359](https://github.com/understory-io/forest/issues/359)) ([e2528b4](https://github.com/understory-io/forest/commit/e2528b4fc6024705012c05ab10f3dfbe49977818))
* **forage:** org settings, visibility, compute and developer pages render with sedge ([#365](https://github.com/understory-io/forest/issues/365)) ([ffb9985](https://github.com/understory-io/forest/commit/ffb99859931c12d366b4cf4e0db0693239206d05))
* **forage:** personal account pages render with sedge ([#364](https://github.com/understory-io/forest/issues/364)) ([b7e8307](https://github.com/understory-io/forest/commit/b7e8307a3115dfa8d54f5ecd515e7c4f67be3d2f))
* **forage:** policies and pipelines pages render with sedge ([#361](https://github.com/understory-io/forest/issues/361)) ([a4c0457](https://github.com/understory-io/forest/commit/a4c045710be9e0b87bd27a3a1ed06323abde8b6b))
* **forage:** project releases page renders with sedge; timeline prefetch is a script file ([#349](https://github.com/understory-io/forest/issues/349)) ([53982fe](https://github.com/understory-io/forest/commit/53982fef857b127ba4c808ea8b9b534a9c1c398c))
* **forage:** registry, public, error and maintenance pages render with sedge ([#367](https://github.com/understory-io/forest/issues/367)) ([e97e8d4](https://github.com/understory-io/forest/commit/e97e8d4e2a497ca67113bf8e4b19c4480ef34074))
* **forage:** release detail page renders with sedge ([#358](https://github.com/understory-io/forest/issues/358)) ([48e39f1](https://github.com/understory-io/forest/commit/48e39f1f60f07bab350ac16c014b9ae9f49f46fc))
* **forage:** security headers on every page, strict CSP in report-only ([#370](https://github.com/understory-io/forest/issues/370)) ([ce9d8f1](https://github.com/understory-io/forest/commit/ce9d8f15cb96539c7c6142017dcad82e742ea68c))
* **forage:** sign-in and verification pages render with sedge ([#366](https://github.com/understory-io/forest/issues/366)) ([db90d46](https://github.com/understory-io/forest/commit/db90d465a60103d3322c970edcf49736f54318a1))
* **forage:** Slack release messages link every stage, destination and plan to its place in Forest ([#343](https://github.com/understory-io/forest/issues/343)) ([efd933f](https://github.com/understory-io/forest/commit/efd933fceeb72ea7f553b76a6d291693d8f504d1))
* **forage:** Slack release messages say succeeded only when every stage has, and thread the detail ([#341](https://github.com/understory-io/forest/issues/341)) ([6229ca8](https://github.com/understory-io/forest/commit/6229ca8709209b237005852a6e39459a07743274))
* **forest-server:** a plan waits while another release holds an unapplied plan for the destination ([#354](https://github.com/understory-io/forest/issues/354)) ([238ca68](https://github.com/understory-io/forest/commit/238ca68dd39647e64f07411b0501e1da996d944f))
* **forest-server:** a releases:read OAuth scope reaches the release read RPCs ([#373](https://github.com/understory-io/forest/issues/373)) ([06d6811](https://github.com/understory-io/forest/commit/06d6811acffecc2ce90b56b646c785b0f88626ea))
* **forest-server:** app tokens can mint assertions for automation ([#382](https://github.com/understory-io/forest/issues/382)) ([74623da](https://github.com/understory-io/forest/commit/74623daf5e507c315cae025edb0456a84449b13a))
* **forest-server:** drain releases on shutdown, and never leave a dead release's state lock behind ([#353](https://github.com/understory-io/forest/issues/353)) ([5b57ea9](https://github.com/understory-io/forest/commit/5b57ea96df9db5da50142b8e9cb7d2b0488c9336))
* **forest-server:** issue short-lived audience-bound assertions with a published JWKS ([#381](https://github.com/understory-io/forest/issues/381)) ([d18f63e](https://github.com/understory-io/forest/commit/d18f63eb9062b9f5266720e4493171ffa0a6a1cb))


### Bug Fixes

* **drift:** refuse incomplete checks as clean results (MB-7) ([#315](https://github.com/understory-io/forest/issues/315)) ([18a7c31](https://github.com/understory-io/forest/commit/18a7c31666449aa945304ca132f2814d0d538f14))
* **forage:** a forest redeploy and a missing manifest no longer log as errors ([#356](https://github.com/understory-io/forest/issues/356)) ([fd981d7](https://github.com/understory-io/forest/commit/fd981d7a51b031ae47fcd88ec456ed16632a05fc))
* **forage:** an email the relay refuses for good is dropped, not redelivered ten times ([#355](https://github.com/understory-io/forest/issues/355)) ([3e87591](https://github.com/understory-io/forest/commit/3e875914f3a19ec99d290eec7bee8cc2528f5883))
* **forage:** an unset value renders as nothing on every page, not as "none" ([#350](https://github.com/understory-io/forest/issues/350)) ([1f4a67d](https://github.com/understory-io/forest/commit/1f4a67d12a68934a62bf4c828078efad99645dd4))
* **forage:** approving or rejecting a plan never redirects off site ([#360](https://github.com/understory-io/forest/issues/360)) ([e0e9483](https://github.com/understory-io/forest/commit/e0e94831f130ca7c614ddecdaa2dbd605429f224))
* **forage:** prevent browser error diagnostic disclosure (FG-F4) ([#316](https://github.com/understory-io/forest/issues/316)) ([8f10a1b](https://github.com/understory-io/forest/commit/8f10a1bb83f69fc57cd53db59902efdf9e401df7))
* **forage:** saving a trigger keeps its destinations; triggers pages render with sedge ([#348](https://github.com/understory-io/forest/issues/348)) ([52786a2](https://github.com/understory-io/forest/commit/52786a22c54f86bef08ee93b62d84fa15ce1d026))
* **forage:** saving a trigger no longer turns its unset patterns into "none" ([#340](https://github.com/understory-io/forest/issues/340)) ([5e449e6](https://github.com/understory-io/forest/commit/5e449e679256be6b33883411226b07d0b765f5cf))
* **forage:** stop Slack unfurling Forest links in release messages into sign-in cards ([#344](https://github.com/understory-io/forest/issues/344)) ([5cc87c8](https://github.com/understory-io/forest/commit/5cc87c82135fdf7116374e4858109d5a8f82ff16))
* **forest-server:** a runner registers only with the configured runner token ([#380](https://github.com/understory-io/forest/issues/380)) ([0d8a5a4](https://github.com/understory-io/forest/commit/0d8a5a4b38f2956a0467831c1890de221a022871))
* **forest-server:** an unknown release slug or project answers NOT_FOUND, not INTERNAL ([#357](https://github.com/understory-io/forest/issues/357)) ([5742142](https://github.com/understory-io/forest/commit/5742142094bfa762c4db16af8d27bb9fbee07c3c))
* **forest-server:** event streams and notifications stay inside the caller's organisation ([#379](https://github.com/understory-io/forest/issues/379)) ([b69dd3b](https://github.com/understory-io/forest/commit/b69dd3b02b379e0ca5e93f2ff22520b60b34fa00))
* **forest-server:** GetArtifactSpec and GetArtifactFiles check the artifact's organisation ([#374](https://github.com/understory-io/forest/issues/374)) ([a1223b4](https://github.com/understory-io/forest/commit/a1223b48e3e1cc1726f62dd0592ccf4f4726f16f))
* **forest-server:** no-op and unapproved plans no longer hold a destination's planning ([#371](https://github.com/understory-io/forest/issues/371)) ([2121e4f](https://github.com/understory-io/forest/commit/2121e4fe49c49191b9a6612a400dd63a2f360a04))
* **forest-server:** refuse annotating another organisation's artifact ([#375](https://github.com/understory-io/forest/issues/375)) ([9e1e9e1](https://github.com/understory-io/forest/commit/9e1e9e17c43a2f42313517e31bf7289633b0915a))
* **forest-server:** Release checks every organisation that owns the artifact ([#376](https://github.com/understory-io/forest/issues/376)) ([ae4c3b4](https://github.com/understory-io/forest/commit/ae4c3b4cee0179ed756446a270f525d3395eda95))
* **forest-server:** signals, health and approvals check the intent's project ([#378](https://github.com/understory-io/forest/issues/378)) ([c4447b8](https://github.com/understory-io/forest/commit/c4447b8accd24c9900130070109386275fbf19e8))
* release messages end honestly when Forest reaps a release or nothing is released ([#345](https://github.com/understory-io/forest/issues/345)) ([caf3e23](https://github.com/understory-io/forest/commit/caf3e238f16a64b7f6763a35f818d107d990842e))


### Performance Improvements

* **terraform:** share one provider plugin cache across runs, and honour tf_parallelism ([#352](https://github.com/understory-io/forest/issues/352)) ([228b715](https://github.com/understory-io/forest/commit/228b715cbee24535ca4499d42c67811acc1b5518))

## [0.3.18](https://github.com/understory-io/forest/compare/v0.3.17...v0.3.18) (2026-11-14)


### Features

* **forage:** org-level Slack + GitHub connections for individual release notifications ([#338](https://github.com/understory-io/forest/issues/338)) ([e5ca53f](https://github.com/understory-io/forest/commit/e5ca53fb8eba577fbf191f8dd62e7273b4cb62c7))
* **forage:** visibility settings for organisations and components ([#336](https://github.com/understory-io/forest/issues/336)) ([2c9d82b](https://github.com/understory-io/forest/commit/2c9d82bc68683dfae8343c44830c6a6733722c29))
* **registry:** read-only public components and organisations, so non-members can depend on them ([#335](https://github.com/understory-io/forest/issues/335)) ([8c6dd99](https://github.com/understory-io/forest/commit/8c6dd991aae45ee02fbfdd5c3bb18f72624ccccd))
* **service-release:** pass arbitrary --set values to prepare ([#333](https://github.com/understory-io/forest/issues/333)) ([46eda77](https://github.com/understory-io/forest/commit/46eda776a2ece0ec9ad93059027898f0249889d1))


### Bug Fixes

* **self:** update notice names the binary that is behind ([#337](https://github.com/understory-io/forest/issues/337)) ([1153947](https://github.com/understory-io/forest/commit/1153947f3b41b2be07936ffe3bb8b0f4452d1bdc))

## [0.3.17](https://github.com/understory-io/forest/compare/v0.3.16...v0.3.17) (2026-10-22)


### Features

* pipeline-first release create, enforced branch/soak policies, runtime version ranges, and the forest Claude Code skill ([#328](https://github.com/understory-io/forest/issues/328)) ([b5175bd](https://github.com/understory-io/forest/commit/b5175bd6c2c51388cfb739b49006efec746a8309))
* **self:** publish and opt into forest's own prereleases ([#329](https://github.com/understory-io/forest/issues/329)) ([9e3a2aa](https://github.com/understory-io/forest/commit/9e3a2aaa0c42b1ba4caf87fe37f0f42761970dcd))


### Bug Fixes

* **deps:** stop trusting emSign ECC Root CA - G3 in the compiled-in webpki roots ([#331](https://github.com/understory-io/forest/issues/331)) ([09f84dc](https://github.com/understory-io/forest/commit/09f84dc2704d56074322845e46385d74ffdaea8f))

## [0.3.16](https://github.com/understory-io/forest/compare/v0.3.15...v0.3.16) (2026-10-20)


### Features

* **global:** `FOREST_PRERELEASE=1` follows prereleases for every unpinned tool ([#326](https://github.com/understory-io/forest/issues/326)) ([54ead1e](https://github.com/understory-io/forest/commit/54ead1e0bf7423f8e291cb103009653f1e5526d1))

## [0.3.15](https://github.com/understory-io/forest/compare/v0.3.14...v0.3.15) (2026-10-20)


### Features

* **components:** `forest components version` for prebuilt builds, and fixes from the agentctl prerelease review ([#325](https://github.com/understory-io/forest/issues/325)) ([d3535da](https://github.com/understory-io/forest/commit/d3535da70b45bc308a754d8c539e9d66ac4e2362))
* **global:** follow a tool's prereleases only when asked, with `add --prerelease` ([#324](https://github.com/understory-io/forest/issues/324)) ([74a78e1](https://github.com/understory-io/forest/commit/74a78e12286f5c6922531ad62354b36719a46764))


### Bug Fixes

* **registry:** send a download's first message with the first bytes, so range fan-out starts at TTFB ([#320](https://github.com/understory-io/forest/issues/320)) ([1fde57c](https://github.com/understory-io/forest/commit/1fde57c91200c438e76a172cc8e179dfd86d067a))

## [0.3.14](https://github.com/understory-io/forest/compare/v0.3.13...v0.3.14) (2026-10-19)


### Features

* **auth:** let an OAuth app publish components with a client-credentials token, and nothing else ([#307](https://github.com/understory-io/forest/issues/307)) ([d240bc1](https://github.com/understory-io/forest/commit/d240bc12621d447ac8dba01a889801045627442e))
* **auth:** let an OAuth app sign a person in with a device code (RFC 8628) ([#317](https://github.com/understory-io/forest/issues/317)) ([566b8a5](https://github.com/understory-io/forest/commit/566b8a59141c5581c857c4e34be78a0bbb388b11))
* **auth:** public OAuth clients (PKCE, loopback), and introspecting user-delegated tokens instead of sessions ([#313](https://github.com/understory-io/forest/issues/313)) ([77bc41c](https://github.com/understory-io/forest/commit/77bc41c0044cce51a9f8bcc5e040259610aeae13))
* **auth:** token introspection for resource servers, and the data gateway's scopes ([#311](https://github.com/understory-io/forest/issues/311)) ([8c7674c](https://github.com/understory-io/forest/commit/8c7674c22b0353d797fd69f0281a3e7bd035066d))
* **cli:** `forest organisation oauth-app update` changes an app from the CLI ([79aa1e7](https://github.com/understory-io/forest/commit/79aa1e7746516d5e01aacc1a6d6be245600a10d0))
* **cli:** `forest organisation oauth-app update` changes an app from the CLI ([#318](https://github.com/understory-io/forest/issues/318)) ([79aa1e7](https://github.com/understory-io/forest/commit/79aa1e7746516d5e01aacc1a6d6be245600a10d0))
* **forage:** add a maintenance mode that answers 503 while keeping health probes up ([#305](https://github.com/understory-io/forest/issues/305)) ([e960fba](https://github.com/understory-io/forest/commit/e960fba77a0e585837be4879279145976df3d935))
* **forage:** introspect a person's token as well as an app's ([#312](https://github.com/understory-io/forest/issues/312)) ([b41b4b5](https://github.com/understory-io/forest/commit/b41b4b597c19d2008b6fe752e13fb3be70e32f1b))
* **forage:** project Settings hub — browse Triggers/Policies/Pipelines with a back button ([#260](https://github.com/understory-io/forest/issues/260)) ([54092cc](https://github.com/understory-io/forest/commit/54092cc4aa82af31babf87f93838454de79f6ad6))
* **forage:** redesign the release swimlane, and delete the renderer it replaced ([#264](https://github.com/understory-io/forest/issues/264)) ([7716620](https://github.com/understory-io/forest/commit/77166202d49292ab581e1f132b46d4d6bc5900f8))
* **forage:** render gate stages, and stop generating provider bindings forage never uses (DATA-775) ([#258](https://github.com/understory-io/forest/issues/258)) ([ad075be](https://github.com/understory-io/forest/commit/ad075bee05a921473551239ce6337fb1c5d154d3))
* **forage:** report how long each page takes, per route, over OTLP ([#267](https://github.com/understory-io/forest/issues/267)) ([b40261e](https://github.com/understory-io/forest/commit/b40261e4a4b331d6bceab04faea5b845eb95ea0c))
* **forage:** restore organisation rule settings ([a78ab89](https://github.com/understory-io/forest/commit/a78ab8949cbfaca1d7570e98b0c9d7c306a8c098))
* **forage:** wire up the supersede-pending policy (DATA-823) ([#263](https://github.com/understory-io/forest/issues/263)) ([cdc65d1](https://github.com/understory-io/forest/commit/cdc65d1ca61c629a637bba5196027fcd14ca50ff))
* **forest:** skip-to-latest — supersede older pending releases (DATA-817) ([#261](https://github.com/understory-io/forest/issues/261)) ([0d5534d](https://github.com/understory-io/forest/commit/0d5534da199d32e9d2ec9137663c58b90c7271cb))
* **pipelines:** a gate stage that waits for evidence, not a duration ([#252](https://github.com/understory-io/forest/issues/252)) ([#254](https://github.com/understory-io/forest/issues/254)) ([5c5fa66](https://github.com/understory-io/forest/commit/5c5fa66b3eb6ac8dead31a63a0497e3148a273bd))
* prepare Mire event-store migration ([fb7cc51](https://github.com/understory-io/forest/commit/fb7cc51380c034558f5087d731329a33f34894f3))
* **provider:** let a provider report signals on the stream it already has ([#252](https://github.com/understory-io/forest/issues/252)) ([#255](https://github.com/understory-io/forest/issues/255)) ([7f91e95](https://github.com/understory-io/forest/commit/7f91e954b6af52a38b1f2c6c543e843068468c5c))
* **registry:** fetch a large binary as parallel byte ranges, and let the configured HTTP/2 windows apply ([45dff62](https://github.com/understory-io/forest/commit/45dff626fdec7cc3326e0b8a3f45fbbca0d50888))
* **registry:** fetch a large binary as parallel byte ranges, and let the configured HTTP/2 windows apply ([#319](https://github.com/understory-io/forest/issues/319)) ([45dff62](https://github.com/understory-io/forest/commit/45dff626fdec7cc3326e0b8a3f45fbbca0d50888))
* **signals:** a release can be told what happened to it ([#252](https://github.com/understory-io/forest/issues/252)) ([#253](https://github.com/understory-io/forest/issues/253)) ([07cf19c](https://github.com/understory-io/forest/commit/07cf19c4e44ec79094f32e3d1f9ba266916f3e71))
* **terraform@1:** assume a role when the destination names one (DATA-732) ([9529edb](https://github.com/understory-io/forest/commit/9529edb4387483cc56e37d21cd24bf9601166c8f))
* **terraform@1:** destroy plan stages and a drift check ([#286](https://github.com/understory-io/forest/issues/286)) ([#299](https://github.com/understory-io/forest/issues/299)) ([794a4ed](https://github.com/understory-io/forest/commit/794a4ed60ff171a8de1d7fecb508bf09868a29ed))
* **terraform@1:** reach a project's state outside a release ([#282](https://github.com/understory-io/forest/issues/282)) ([#295](https://github.com/understory-io/forest/issues/295)) ([0ca01da](https://github.com/understory-io/forest/commit/0ca01da576b9dd73ce5cd1ead9be1cf4f3ddc041))


### Bug Fixes

* **ci:** pull minio from Chainguard; quay now refuses anonymous pulls ([#297](https://github.com/understory-io/forest/issues/297)) ([8ff3860](https://github.com/understory-io/forest/commit/8ff386001e4b3dae75d853a7882dc43350d0b473))
* **ci:** track rust:1.98-trixie, a tag that exists (DATA-739) ([950b979](https://github.com/understory-io/forest/commit/950b979ab854f96c098becdec15275f547eb3322))
* **cli:** name the server publish uploads to, and accept --forest-server after the subcommand ([#301](https://github.com/understory-io/forest/issues/301)) ([1dc0370](https://github.com/understory-io/forest/commit/1dc03703c7d8ab9eaf52c65bc6efefa3f708c078))
* **cli:** show a plan parked awaiting approval and exit, instead of waiting on the approver ([#302](https://github.com/understory-io/forest/issues/302)) ([52685f3](https://github.com/understory-io/forest/commit/52685f38f257a80cdc26673ccdd728dec847bd9d))
* **codegen:** serde defaults for defaulted structs, lists, maps and enums ([#287](https://github.com/understory-io/forest/issues/287)) ([#290](https://github.com/understory-io/forest/issues/290)) ([a8539cd](https://github.com/understory-io/forest/commit/a8539cd5f652f49848de4cfd4fc39873f994ab22))
* **destinations:** an undeclared project no longer widens onto kinds it never renders ([#288](https://github.com/understory-io/forest/issues/288)) ([#291](https://github.com/understory-io/forest/issues/291)) ([8257d3c](https://github.com/understory-io/forest/commit/8257d3c0a662cb570e260d9dedfd436cd2f6f5e2))
* **flux@1:** retry a GitOps push that lost a race with another release ([#306](https://github.com/understory-io/forest/issues/306)) ([1a55582](https://github.com/understory-io/forest/commit/1a555826d87d5b3c94bceafe5c4f50f6b7e7d4a9))
* **flux@1:** say when the reconcile webhook failed, retry it, and stop logging its token ([#298](https://github.com/understory-io/forest/issues/298)) ([#300](https://github.com/understory-io/forest/issues/300)) ([58fb48a](https://github.com/understory-io/forest/commit/58fb48a797d68c637f28543e701c4028be90e40f))
* **forage:** a swimlane bubble answers for itself, and halve the JS bundle ([#265](https://github.com/understory-io/forest/issues/265)) ([0911b7b](https://github.com/understory-io/forest/commit/0911b7b7251b860422cd3a22dca85e7fab6b5504))
* **forage:** address release rules by id, not by name ([#259](https://github.com/understory-io/forest/issues/259)) ([2e118ba](https://github.com/understory-io/forest/commit/2e118bad8d66d4fc80c60ea04ec925b967b887b1))
* **forage:** give a failed stage's error a block, not a cell in the row ([#271](https://github.com/understory-io/forest/issues/271)) ([6bc4139](https://github.com/understory-io/forest/commit/6bc4139c06384c05260abcfb86633df66e7dde68))
* **forage:** give the request-duration histogram buckets scaled for seconds ([#268](https://github.com/understory-io/forest/issues/268)) ([a221b12](https://github.com/understory-io/forest/commit/a221b1209185e315f4ec30b5fda053f76596241d))
* **forage:** report the build time as RFC 3339 when CI stamps Unix seconds ([#304](https://github.com/understory-io/forest/issues/304)) ([9dde283](https://github.com/understory-io/forest/commit/9dde2832486c1284b256b6b3e1a4904dc5dd8c94))
* **forage:** say why an organisation could not be created, not just that it failed ([#303](https://github.com/understory-io/forest/issues/303)) ([0862ff4](https://github.com/understory-io/forest/commit/0862ff4f01b589ac78111953bbad1bc7f1d40aa9))
* **forage:** show the plan on the page that asks you to approve it ([#270](https://github.com/understory-io/forest/issues/270)) ([f47c433](https://github.com/understory-io/forest/commit/f47c43339ab9aa0de3f24a1d432f7816529efa4c))
* **forage:** the swim lane says a placement failed and links to why ([#272](https://github.com/understory-io/forest/issues/272)) ([a01055d](https://github.com/understory-io/forest/commit/a01055d9c1a1a19f60a2a386b19774643e4b8461))
* **forest-server:** pin OpenTofu, and document config-driven adoption ([#283](https://github.com/understory-io/forest/issues/283)) ([#289](https://github.com/understory-io/forest/issues/289)) ([e70a4f5](https://github.com/understory-io/forest/commit/e70a4f59bb77db54636216e7432274d4c98e9b6d))
* **forest:** give each acceptance test its own database pool ([bdf677f](https://github.com/understory-io/forest/commit/bdf677fbb6f814198f3335b427eb849e4c85b2fe))
* **forest:** look up a binary in a given search path, not by overwriting PATH ([f0b77cc](https://github.com/understory-io/forest/commit/f0b77ccdf20b6e8dfb06c99b3c88bb3319642653))
* **forest:** make the test suite compile again ([1ae3ff0](https://github.com/understory-io/forest/commit/1ae3ff047b587b4e77e57a1216797e84056ee165))
* **forest:** name the branch the flux git test pushes to ([2546797](https://github.com/understory-io/forest/commit/2546797a91ac60a41835bb40bb97f5c21d2d9eb8))
* **forest:** publish names the context it publishes to, not the active one ([#309](https://github.com/understory-io/forest/issues/309)) ([de69341](https://github.com/understory-io/forest/commit/de69341fcb7df8314416c607b1c4ef477629db2f))
* **forest:** pull minio from quay, the registry that still serves it ([2a73fd8](https://github.com/understory-io/forest/commit/2a73fd834742af3757c52f8e716009781660e1d6))
* **forest:** regenerate the sqlx offline cache, and delete the stale copy at the workspace root ([126a50f](https://github.com/understory-io/forest/commit/126a50f6056b99f32f81bb0badd7bcd1e164a372))
* **forest:** stop the cache reporting a miss for an entry that just landed ([e1a04b2](https://github.com/understory-io/forest/commit/e1a04b2a45cd05f2e3f72397b830043b2891be43))
* install a rustls provider and add mire-migrate for the cutover (DATA-739) ([90ee45b](https://github.com/understory-io/forest/commit/90ee45b863fe12aa5acfb4535b0016ae3b8c3151))
* **service-release:** install deno for components with deno hooks ([#308](https://github.com/understory-io/forest/issues/308)) ([ff285e6](https://github.com/understory-io/forest/commit/ff285e66b6e2f79c6949d88f23af2d43323d7eaf))
* **terraform@1:** apply the plan that was approved, not a fresh one ([#284](https://github.com/understory-io/forest/issues/284)) ([#292](https://github.com/understory-io/forest/issues/292)) ([bd11eaa](https://github.com/understory-io/forest/commit/bd11eaad7440a6488320f5637ec899c5b02fd291))
* **terraform@1:** one state per destination, without moving any existing state ([#285](https://github.com/understory-io/forest/issues/285)) ([#294](https://github.com/understory-io/forest/issues/294)) ([9516605](https://github.com/understory-io/forest/commit/95166053e915dfb8e14dad440adba296deeaaea2))
* **terraform@1:** the state server checks the credential it issues ([#281](https://github.com/understory-io/forest/issues/281)) ([#293](https://github.com/understory-io/forest/issues/293)) ([7c28e21](https://github.com/understory-io/forest/commit/7c28e211d75c8b0474279a95e7008271562fd70b))


### Performance Improvements

* **ci:** stop paying 32 cores for work that is not happening ([#274](https://github.com/understory-io/forest/issues/274)) ([9cde291](https://github.com/understory-io/forest/commit/9cde29141f4416b4247f497abc743bd6d53c8770))
* **forage:** start the timeline request while the bundle is still downloading ([#266](https://github.com/understory-io/forest/issues/266)) ([188d74c](https://github.com/understory-io/forest/commit/188d74cf5d14251a00c05ced9a8bda1ad8de027c))
* **forest-server:** stop the acceptance suite paying production password cost ([#280](https://github.com/understory-io/forest/issues/280)) ([f6fc6a8](https://github.com/understory-io/forest/commit/f6fc6a85d8340c75f0e70dcd119043b1955c6e71))
* **forest:** fetch every annotation's destinations in one query ([#269](https://github.com/understory-io/forest/issues/269)) ([f881bae](https://github.com/understory-io/forest/commit/f881baeb26bc49811adffb188aeadc249f3ddc40))

## [0.3.13](https://github.com/understory-io/forest/compare/v0.3.12...v0.3.13) (2026-09-07)


### Features

* **release:** let --set reach the deployment config block (DATA-710) ([#239](https://github.com/understory-io/forest/issues/239)) ([d9f7861](https://github.com/understory-io/forest/commit/d9f78619d8949a4509f47b59e15ccebb0ba247a8))


### Bug Fixes

* **notifications:** personal release notifications only reach the release owner (DATA-723) ([#241](https://github.com/understory-io/forest/issues/241)) ([03071ce](https://github.com/understory-io/forest/commit/03071ce84830cdf8c7ea910b25e103c2a5b53006))

## [0.3.12](https://github.com/understory-io/forest/compare/v0.3.11...v0.3.12) (2026-09-04)


### Features

* **auth:** show a QR for the device-login URL ([06e3c31](https://github.com/understory-io/forest/commit/06e3c3137f3001efc120f9654e04a10603fb5236))
* **service-release:** let a release pin the image it deploys ([da473f6](https://github.com/understory-io/forest/commit/da473f6a389f498e8219ad6a9a0483fbfc44650d))


### Bug Fixes

* **forage:** order dashboard activity by release time, not by project ([#233](https://github.com/understory-io/forest/issues/233)) ([a3fac65](https://github.com/understory-io/forest/commit/a3fac65d6fcd803183812b62c5dd915acfcfdcf8))
* **publish:** one handle for a component's files, so templates actually ship ([9437ed9](https://github.com/understory-io/forest/commit/9437ed9ddc1d921bcf857914fa64b7575408bcfc))
* **publish:** stage the payload under .forest, and let a component declare its paths ([aace81b](https://github.com/understory-io/forest/commit/aace81b962636f3e90dd0e50477a99941555942f))
* **release:** build the linux binaries against an older glibc ([c160541](https://github.com/understory-io/forest/commit/c160541b320dd297acc998db66f810636692b730))

## [0.3.11](https://github.com/understory-io/forest/compare/v0.3.10...v0.3.11) (2026-09-02)


### Bug Fixes

* **forest-server:** respect the destination types a project declared ([#231](https://github.com/understory-io/forest/issues/231)) ([9d48b17](https://github.com/understory-io/forest/commit/9d48b17a0ec4bac793d39b7e469762917bd466b8))

## [0.3.10](https://github.com/understory-io/forest/compare/v0.3.9...v0.3.10) (2026-09-01)


### Features

* **forage:** fuzzy type-to-filter search in the breadcrumb switchers ([#222](https://github.com/understory-io/forest/issues/222)) ([a29e106](https://github.com/understory-io/forest/commit/a29e106fdad1d580c0d19937669b9d8dafdf8188))
* **sdk:** a project can say where it deploys ([#223](https://github.com/understory-io/forest/issues/223)) ([928f3e1](https://github.com/understory-io/forest/commit/928f3e1d1f5b3cfe955287fcd58f3b605827e0c9))


### Bug Fixes

* **forest-server:** release to the destinations a project declared, not the whole environment ([#229](https://github.com/understory-io/forest/issues/229)) ([8d40ce6](https://github.com/understory-io/forest/commit/8d40ce6d0fa1bf2c059ed7a31f6fd761dcc3ed83))
* **server:** publish the CUE module for components that ship their own cue.mod ([#225](https://github.com/understory-io/forest/issues/225)) ([cc39058](https://github.com/understory-io/forest/commit/cc3905839a839de1e49ee85079c0b9ac7e999e7f))

## [0.3.9](https://github.com/understory-io/forest/compare/v0.3.8...v0.3.9) (2026-08-31)


### Features

* **ci:** a reusable workflow for releasing a service that already exists ([#220](https://github.com/understory-io/forest/issues/220)) ([6d6b0a2](https://github.com/understory-io/forest/commit/6d6b0a2e822f14b396735a6c7d7532e0cb2f7c03))
* **ci:** track service-release through a mutable `stable` branch ([#221](https://github.com/understory-io/forest/issues/221)) ([77de6fa](https://github.com/understory-io/forest/commit/77de6fa2d9462548f33f9ac5f197769b0fb289c0))


### Bug Fixes

* **ci:** verify a published component parses, and republish the three that did not ([#218](https://github.com/understory-io/forest/issues/218)) ([75229ab](https://github.com/understory-io/forest/commit/75229ab2c9e098f455931427814247ce45f10ae8))

## [0.3.8](https://github.com/understory-io/forest/compare/v0.3.7...v0.3.8) (2026-08-31)


### Features

* add organisation rule sets ([32187a8](https://github.com/understory-io/forest/commit/32187a8b0d623ce212bfca7c9fa6c927533d175e))


### Bug Fixes

* **forest:** a project can declare destinations without a component ([#213](https://github.com/understory-io/forest/issues/213)) ([0d42f3f](https://github.com/understory-io/forest/commit/0d42f3f17bb29512b3e136c0b4c565ac886a82be))
* **forest:** evaluate CUE from the directory that owns the module ([#215](https://github.com/understory-io/forest/issues/215)) ([fb6cdb4](https://github.com/understory-io/forest/commit/fb6cdb4590d3dc58c479dada6490008672d00782))
* **forest:** publish a component's cue.mod/module.cue ([#212](https://github.com/understory-io/forest/issues/212)) ([e347387](https://github.com/understory-io/forest/commit/e347387030cbcb6f191a1febaa1b0855354d5303))

## [0.3.7](https://github.com/understory-io/forest/compare/v0.3.6...v0.3.7) (2026-08-31)


### Features

* add organisation rule sets ([32187a8](https://github.com/understory-io/forest/commit/32187a8b0d623ce212bfca7c9fa6c927533d175e))
* detect ci release context ([ad35401](https://github.com/understory-io/forest/commit/ad35401085e455973d3328d0bed76acc38165ac4))


### Bug Fixes

* **forest:** a project can declare destinations without a component ([#213](https://github.com/understory-io/forest/issues/213)) ([0d42f3f](https://github.com/understory-io/forest/commit/0d42f3f17bb29512b3e136c0b4c565ac886a82be))
* **forest:** publish a component's cue.mod/module.cue ([#212](https://github.com/understory-io/forest/issues/212)) ([e347387](https://github.com/understory-io/forest/commit/e347387030cbcb6f191a1febaa1b0855354d5303))

## [0.3.6](https://github.com/understory-io/forest/compare/v0.3.5...v0.3.6) (2026-08-28)


### Features

* **forest-server:** a generic destination is a place, projects supply the rest ([#209](https://github.com/understory-io/forest/issues/209)) ([fe6d718](https://github.com/understory-io/forest/commit/fe6d718c9b3771c1bcd576bb5e18804344aa779b))


### Bug Fixes

* **forest-server:** notify the author, not the token owner ([#208](https://github.com/understory-io/forest/issues/208)) ([5aeb972](https://github.com/understory-io/forest/commit/5aeb9724373414f34f1904160ec0e0b0e3e7cfd9))

## [0.3.5](https://github.com/understory-io/forest/compare/v0.3.4...v0.3.5) (2026-08-28)


### Features

* **ci:** publish a component's binaries as one step ([#205](https://github.com/understory-io/forest/issues/205)) ([6a5b3bd](https://github.com/understory-io/forest/commit/6a5b3bd5541e3edf4b96ee0a7d527ee05b71f6d5))

## [0.3.4](https://github.com/understory-io/forest/compare/v0.3.3...v0.3.4) (2026-08-28)


### Features

* **release:** attribute a release to whoever wrote the commit ([#203](https://github.com/understory-io/forest/issues/203)) ([3ffb533](https://github.com/understory-io/forest/commit/3ffb533fe5d186aed9926ec5b5c58be85fa22a98))

## [0.3.3](https://github.com/understory-io/forest/compare/v0.3.2...v0.3.3) (2026-08-28)


### Features

* **forest-server:** forest/generic@1 — destination types implemented by an external provider ([#200](https://github.com/understory-io/forest/issues/200)) ([27657b9](https://github.com/understory-io/forest/commit/27657b97a1ca7fc2f98d0a587678285c11603731))


### Bug Fixes

* **forest-server:** --destination selects destinations, it does not add them ([#202](https://github.com/understory-io/forest/issues/202)) ([388d4c3](https://github.com/understory-io/forest/commit/388d4c3be6cf6aef0a786b83b036f54f9e4b505c))

## [0.3.2](https://github.com/understory-io/forest/compare/v0.3.1...v0.3.2) (2026-08-27)


### Features

* **publish:** warn when a tool ships only one platform ([#125](https://github.com/understory-io/forest/issues/125)) ([1f62387](https://github.com/understory-io/forest/commit/1f623878e31072bfa0bfac24caeeb269e5fe54a0))

## [0.3.1](https://github.com/understory-io/forest/compare/v0.3.0...v0.3.1) (2026-08-27)


### Bug Fixes

* **forage:** clear a superseded lane warning once a newer release goes live ([#197](https://github.com/understory-io/forest/issues/197)) ([089b92f](https://github.com/understory-io/forest/commit/089b92ff2bc7b83e00f021521ab5e6e2bce02c64))

## [0.3.0](https://github.com/understory-io/forest/compare/v0.2.20...v0.3.0) (2026-08-26)


### ⚠ BREAKING CHANGES

* **publish:** `forest publish` now fails when `.forest/component/output/` is empty instead of falling back to a binary found elsewhere in the working tree, and `forest run` / `forest validate` no longer resolve a component from a cargo `target/debug` or `target/release` build. Run `forest run build` first; for the forest-contrib build components, `mise run contrib:stage`.

### Features

* **directory:** machine-facing lookup from external identity to linked accounts ([#181](https://github.com/understory-io/forest/issues/181)) ([975a0b0](https://github.com/understory-io/forest/commit/975a0b04550671d97765b160ae071d2de6c5eca4))
* **forage:** Releases view shows last 20 with "Show more" (DATA-659) ([#185](https://github.com/understory-io/forest/issues/185)) ([b176a35](https://github.com/understory-io/forest/commit/b176a353b20d99483f23edeaebc231e4d21f1d30))
* **forage:** tell live, in-flight and past deploys apart on the lanes (DATA-661) ([#187](https://github.com/understory-io/forest/issues/187)) ([19bd7ec](https://github.com/understory-io/forest/commit/19bd7ec44e20c9c8c4fe4cc6a960e664ad5e0b18))


### Bug Fixes

* **destination:** let a destination that predates the event store be updated ([#180](https://github.com/understory-io/forest/issues/180)) ([d996b66](https://github.com/understory-io/forest/commit/d996b66302ae4cd3cfd8cf8a7ef62bcc5b88d97c))
* **directory:** match either provider spelling, whichever the row has ([#184](https://github.com/understory-io/forest/issues/184)) ([b6c13f9](https://github.com/understory-io/forest/commit/b6c13f99a249d68fea56a5f6b413016f8724e32a))
* **directory:** match the provider spelling the write path actually stores ([#183](https://github.com/understory-io/forest/issues/183)) ([24febc4](https://github.com/understory-io/forest/commit/24febc46f86988d13d1a8bdd8df3d29b2e5b54a9))
* **forage:** keep superseded releases on the timeline (DATA-660) ([#186](https://github.com/understory-io/forest/issues/186)) ([5d957d2](https://github.com/understory-io/forest/commit/5d957d2ab30d188a33f10cd209d3b079329c1faf))
* **forest:** return a project's whole release history, not the last 50 (DATA-662) ([#188](https://github.com/understory-io/forest/issues/188)) ([530dda8](https://github.com/understory-io/forest/commit/530dda81d49107b0f5f108193eb018be73333c62))
* **publish:** publish only from `.forest`, and delete the cargo `target/` probe (DATA-654) ([#175](https://github.com/understory-io/forest/issues/175)) ([39e07f9](https://github.com/understory-io/forest/commit/39e07f9218c4127e36afeec24c4de880d6af120d))

## [0.2.20](https://github.com/understory-io/forest/compare/v0.2.19...v0.2.20) (2026-08-25)


### Bug Fixes

* **destination:** stop 'update --metadata' deleting the keys it does not name ([#176](https://github.com/understory-io/forest/issues/176)) ([54b165d](https://github.com/understory-io/forest/commit/54b165d9b4200d851e904e4c5dac1940198d3eb3))
* **release:** commit the synced Cargo.lock instead of only building with it ([#174](https://github.com/understory-io/forest/issues/174)) ([c80fbeb](https://github.com/understory-io/forest/commit/c80fbeb6c25c99c8e0d4c2d50790ee7ec344928e))
* **release:** sync Cargo.lock without cargo, which cannot run there ([#178](https://github.com/understory-io/forest/issues/178)) ([22e1bf6](https://github.com/understory-io/forest/commit/22e1bf6de7eb739a3dd582cfe90d265a3cf70d2e))

## [0.2.19](https://github.com/understory-io/forest/compare/v0.2.18...v0.2.19) (2026-08-25)


### Features

* **forage:** mark an existing metadata key sensitive from the UI (one-way) ([#170](https://github.com/understory-io/forest/issues/170)) ([d217689](https://github.com/understory-io/forest/commit/d217689893bca74b1d41aad5b27fb6d888828851))
* **release:** give annotate machine-readable output, and reconcile stuck intents ([#169](https://github.com/understory-io/forest/issues/169)) ([51c3e79](https://github.com/understory-io/forest/commit/51c3e7915c64697421b5059e69dff2f2dd4aa456))

## [0.2.18](https://github.com/understory-io/forest/compare/v0.2.17...v0.2.18) (2026-08-25)


### Features

* **oauth:** expose grant types in the UI, and let them be changed ([#165](https://github.com/understory-io/forest/issues/165)) ([91b4082](https://github.com/understory-io/forest/commit/91b4082edd24d380e3572fac693e0c3fa05330cd))


### Bug Fixes

* **release:** finalize the intent when a release is reported failed ([#164](https://github.com/understory-io/forest/issues/164)) ([b03f0b1](https://github.com/understory-io/forest/commit/b03f0b186c23e34852b7905dab4f43c6299bb475))

## [0.2.17](https://github.com/understory-io/forest/compare/v0.2.16...v0.2.17) (2026-08-25)


### Bug Fixes

* **destination:** mark reconcile_url sensitive; point db:prepare at the cache CI reads ([#154](https://github.com/understory-io/forest/issues/154)) ([afe424e](https://github.com/understory-io/forest/commit/afe424e075c4a47fd268bb8fbe6a5b06339e34a7))
* **oauth:** enforce grant_types on the authorization-code flow too ([#161](https://github.com/understory-io/forest/issues/161)) ([4836bd0](https://github.com/understory-io/forest/commit/4836bd0979dda5c7528ac98858925af5991c1b47))
* **release:** record a failed external deploy as a release, not a notification ([#163](https://github.com/understory-io/forest/issues/163)) ([40fe966](https://github.com/understory-io/forest/commit/40fe96665e33f4ef025d93b289bd76e32c380725))

## [0.2.16](https://github.com/understory-io/forest/compare/v0.2.15...v0.2.16) (2026-08-24)


### Features

* **oauth:** add the client_credentials grant for machine-to-machine auth ([#158](https://github.com/understory-io/forest/issues/158)) ([355eda0](https://github.com/understory-io/forest/commit/355eda05b92632643331f7a2ade2392df2ac0207))
* **release:** say a release is pending, and let CI report it failed (DATA-637) ([#160](https://github.com/understory-io/forest/issues/160)) ([10be0a8](https://github.com/understory-io/forest/commit/10be0a84c09fbaebbedde964dc0932baffb673ba))

## [0.2.15](https://github.com/understory-io/forest/compare/v0.2.14...v0.2.15) (2026-08-21)


### Features

* **destination:** withhold sensitive metadata values, reveal per key ([#152](https://github.com/understory-io/forest/issues/152)) ([0782568](https://github.com/understory-io/forest/commit/0782568b31bfa2c4bc686188d84a4fc3c19baf95))


### Bug Fixes

* **server:** report the latest stable version, not a higher prerelease ([#156](https://github.com/understory-io/forest/issues/156)) ([1821fef](https://github.com/understory-io/forest/commit/1821fef80a7e6a2bf033c7712b8eab6048cc04e7))
* **version:** range specs no longer resolve to a prerelease ([#155](https://github.com/understory-io/forest/issues/155)) ([8200bbe](https://github.com/understory-io/forest/commit/8200bbeecbe6f2fbf358dab2d6d3e6b8b69a288c))

## [0.2.14](https://github.com/understory-io/forest/compare/v0.2.13...v0.2.14) (2026-08-20)


### Bug Fixes

* **shell:** stop a tool snippet's compdef call from erroring at startup (DATA-588) ([#150](https://github.com/understory-io/forest/issues/150)) ([fc8d05c](https://github.com/understory-io/forest/commit/fc8d05c0e394b77d325cc7c94e3d1f91e805499a))

## [0.2.13](https://github.com/understory-io/forest/compare/v0.2.12...v0.2.13) (2026-08-20)


### Bug Fixes

* **ci:** install the newest forest release that is actually published ([#146](https://github.com/understory-io/forest/issues/146)) ([184550a](https://github.com/understory-io/forest/commit/184550a499892dfc2e0b16a4df3150f372eed6cf))
* **global:** stop version bumps from deleting shell integrations, add an opt-out (DATA-588) ([#148](https://github.com/understory-io/forest/issues/148)) ([80f207c](https://github.com/understory-io/forest/commit/80f207c5af4c78532b6050b174384d4f63c57804))

## [0.2.12](https://github.com/understory-io/forest/compare/v0.2.11...v0.2.12) (2026-08-19)


### Bug Fixes

* **ci:** install cue as a plain binary so build-component publishes hit prod ([#143](https://github.com/understory-io/forest/issues/143)) ([57c4329](https://github.com/understory-io/forest/commit/57c4329721ac6374c5cbd7adcb8302fe9c8b0ca9))
* **publish:** honour --dry-run on the external path and for metadata sync (DATA-588) ([#145](https://github.com/understory-io/forest/issues/145)) ([b95e7a4](https://github.com/understory-io/forest/commit/b95e7a40d7d264be9a4440692f6e2ed85935d6c9))

## [0.2.11](https://github.com/understory-io/forest/compare/v0.2.10...v0.2.11) (2026-08-19)


### Bug Fixes

* **ci:** give each build leg's tarball a unique filename ([#141](https://github.com/understory-io/forest/issues/141)) ([fd81c80](https://github.com/understory-io/forest/commit/fd81c80844e5502885bb81505190f2bd996d85a5))
* **ci:** set CUE_REGISTRY explicitly in the publish workflows ([#138](https://github.com/understory-io/forest/issues/138)) ([0e4892e](https://github.com/understory-io/forest/commit/0e4892ecff3e7f69be71248b1fed1d1b01af620a))
* **global:** capture shell integration for already-cached tools (DATA-588) ([#140](https://github.com/understory-io/forest/issues/140)) ([b9d0447](https://github.com/understory-io/forest/commit/b9d044746a8504477e1dbd01e2807300a2962419))

## [0.2.10](https://github.com/understory-io/forest/compare/v0.2.9...v0.2.10) (2026-08-19)


### Features

* **global:** let components declare their own shell integration (DATA-588) ([#133](https://github.com/understory-io/forest/issues/133)) ([2ae3ccd](https://github.com/understory-io/forest/commit/2ae3ccdca1c054faa8b4d40765ca838bad3be57d))


### Bug Fixes

* **ci:** derive CUE_REGISTRY in the publish workflow's resolve step ([#131](https://github.com/understory-io/forest/issues/131)) ([d64e588](https://github.com/understory-io/forest/commit/d64e588df1cbf3bbebe0a787460bfa6470085f01))
* **server:** a prerelease version no longer breaks the component detail view ([#134](https://github.com/understory-io/forest/issues/134)) ([bfd6b16](https://github.com/understory-io/forest/commit/bfd6b1679c6f3588bd4274579ecd793664f8bcf2))

## [0.2.9](https://github.com/understory-io/forest/compare/v0.2.8...v0.2.9) (2026-08-19)


### Features

* **forest:** publish components from CI on a tagged release ([#128](https://github.com/understory-io/forest/issues/128)) ([de49361](https://github.com/understory-io/forest/commit/de493613a4aeb33b27e8bccabcb22bc516d28492))

## [0.2.8](https://github.com/understory-io/forest/compare/v0.2.7...v0.2.8) (2026-08-12)


### Features

* **global:** store component binaries under &lt;hash&gt;/&lt;name&gt; so argv0 is the real name (DATA-510) ([#127](https://github.com/understory-io/forest/issues/127)) ([84c95ca](https://github.com/understory-io/forest/commit/84c95ca82754ce4dd3f4fa4b6f86e29d82fdb928))
* **observability:** surface build provenance and page timings (DATA-505) ([#123](https://github.com/understory-io/forest/issues/123)) ([c591321](https://github.com/understory-io/forest/commit/c591321fe41f26519c9ab443d702163283091608))

## [0.2.7](https://github.com/understory-io/forest/compare/v0.2.6...v0.2.7) (2026-08-12)


### Features

* **build:** stamp the component version into built binaries ([#120](https://github.com/understory-io/forest/issues/120)) ([fb2d8f9](https://github.com/understory-io/forest/commit/fb2d8f9e6b544901098c1075f9efae201317fe93))


### Performance Improvements

* **downloads:** stream binaries and fan out registry calls (DATA-505) ([#122](https://github.com/understory-io/forest/issues/122)) ([80f1585](https://github.com/understory-io/forest/commit/80f1585b23b7819388b4a1a12ce410b57c35dbf5))

## [0.2.6](https://github.com/understory-io/forest/compare/v0.2.5...v0.2.6) (2026-08-11)


### Features

* **publish:** upload every built platform, and allow cgo for Go builds ([#117](https://github.com/understory-io/forest/issues/117)) ([e1659c1](https://github.com/understory-io/forest/commit/e1659c1643e3079e7f05d603eb64c81883856c7e))

## [0.2.5](https://github.com/understory-io/forest/compare/v0.2.4...v0.2.5) (2026-07-15)


### Features

* **forest:** add fish as option for 'forest shell' ([#116](https://github.com/understory-io/forest/issues/116)) ([8bbc462](https://github.com/understory-io/forest/commit/8bbc4622dbcf69ea78d12da0f8b2146e376596d4))
* **forest:** DATA-420 make global shims discoverable to spawned shells ([#113](https://github.com/understory-io/forest/issues/113)) ([d81879c](https://github.com/understory-io/forest/commit/d81879ce45d31d7aa3fa2f5c0129f84fb2bd4441))

## [0.2.4](https://github.com/understory-io/forest/compare/v0.2.3...v0.2.4) (2026-06-19)


### Features

* **forest:** make global sync invisible, auto-update in background, honour pins ([#108](https://github.com/understory-io/forest/issues/108)) ([a472e99](https://github.com/understory-io/forest/commit/a472e99f395b331883775f1efbda87af84c5b2a0))
* **forest:** render `forest run` output for --format, reinterpret build summary ([#111](https://github.com/understory-io/forest/issues/111)) ([528e580](https://github.com/understory-io/forest/commit/528e5806dbd3caec31a9f1f5e9fa9aa39b610590))


### Bug Fixes

* **forest:** re-store local binary when cache blob is missing ([#109](https://github.com/understory-io/forest/issues/109)) ([3f02587](https://github.com/understory-io/forest/commit/3f025878732f682be050fe9c4d61a9d1f2bf1bfb))

## [0.2.3](https://github.com/understory-io/forest/compare/v0.2.2...v0.2.3) (2026-06-19)


### Features

* **forest:** interactive terminal UI foundation + warn-only logging ([#104](https://github.com/understory-io/forest/issues/104)) ([2c82fc6](https://github.com/understory-io/forest/commit/2c82fc63a65db5cdec3afec91fa22ef38731e8ee))
* **forest:** progress bars on component upload/download (DATA-312) ([#107](https://github.com/understory-io/forest/issues/107)) ([a879dde](https://github.com/understory-io/forest/commit/a879dde68ab2658b11ca97c2c606cf1160dee2ca))


### Bug Fixes

* **forest:** translate macOS→darwin for binary downloads in `forest update` ([#105](https://github.com/understory-io/forest/issues/105)) ([9a7eeaa](https://github.com/understory-io/forest/commit/9a7eeaa0db3320ba65762a9a51f1e238cef9bc74))

## [0.2.2](https://github.com/understory-io/forest/compare/v0.2.1...v0.2.2) (2026-06-19)


### Bug Fixes

* **forest:** register commands for versioned v2 binary components ([#101](https://github.com/understory-io/forest/issues/101)) ([8222b25](https://github.com/understory-io/forest/commit/8222b2533041456b75a873622fb4ef84583e50a9))
* **forest:** request macOS binary downloads under the "darwin" os key (DATA-312) ([#100](https://github.com/understory-io/forest/issues/100)) ([736bee4](https://github.com/understory-io/forest/commit/736bee4e55ebe9ec3f13c7d2505f1b17800668f5))

## [0.2.1](https://github.com/understory-io/forest/compare/v0.2.0...v0.2.1) (2026-06-19)


### Features

* cleanup ([f3f4efd](https://github.com/understory-io/forest/commit/f3f4efd75bc967907740d5601d0dceddac0fe8b0))
* **forage:** show when each component version was published ([315c451](https://github.com/understory-io/forest/commit/315c451bb2b8150be278203234318922ef3f235d))
* move components around ([39d8c12](https://github.com/understory-io/forest/commit/39d8c126f321b3d8e1cae6da7a7495b39d56f56f))
* remove noise ([26b97d3](https://github.com/understory-io/forest/commit/26b97d36ed8dee2821aac0d1f66cac74f3e85b84))
* wide fmt and fix ecs-service ([c49f89e](https://github.com/understory-io/forest/commit/c49f89e75d195388bf79e28b145b84c27c4f56bd))


### Bug Fixes

* **forage:** make the forest logo a home button to /dashboard (DATA-248) ([462af17](https://github.com/understory-io/forest/commit/462af17e30e3a57a7b3f33d5f4cf6b9c6e850d69))

## [0.2.0](https://github.com/understory-io/forest/compare/v0.1.16...v0.2.0) (2026-06-19)


### ⚠ BREAKING CHANGES

* **forest:** remove the bespoke `forest build` command (DATA-312)

### Features

* **components:** add build-rust / build-go / build-docker components (DATA-312) ([8379667](https://github.com/understory-io/forest/commit/83796674a80a25332139f350e367c7628fe7ff52))
* **forest:** build-dispatch primitives — requires.tools + passthrough (DATA-312) ([88443ef](https://github.com/understory-io/forest/commit/88443ef01d6147a132138edf7b09f422e7d0ee6e))
* **forest:** dispatch streaming + tool-gated component invocations (DATA-312) ([4a859d8](https://github.com/understory-io/forest/commit/4a859d8280b47078869f6e59c75fe26861612113))
* **forest:** hidden `forest bootstrap` to publish workspace components (DATA-312) ([db2f081](https://github.com/understory-io/forest/commit/db2f081726b4ba1cca455babbcb230d3709582cf))
* **forest:** remove the bespoke `forest build` command (DATA-312) ([82beb8c](https://github.com/understory-io/forest/commit/82beb8c30f8215730175d4adef34b0d75ac3929a))
* **forest:** route build/publish errors through miette (DATA-312) ([9ed49bf](https://github.com/understory-io/forest/commit/9ed49bf31b435ec3314f72a843bec693021d5a15))

## [0.1.16](https://github.com/understory-io/forest/compare/v0.1.15...v0.1.16) (2026-06-17)


### Features

* **forage:** show include{env} defaults on the component page ([557a5b8](https://github.com/understory-io/forest/commit/557a5b8d662be2dbe6b5d7430d78eebbaa23c32c))
* **server:** store canonical manifest_hash on publish (+ backfill) ([#82](https://github.com/understory-io/forest/issues/82)) ([e9b55a5](https://github.com/understory-io/forest/commit/e9b55a52d8a5095dac26230b5a61486b6cd1a43d))

## [0.1.15](https://github.com/understory-io/forest/compare/v0.1.14...v0.1.15) (2026-06-17)


### Features

* **cli:** show include{env} defaults in components show ([aa99de4](https://github.com/understory-io/forest/commit/aa99de422c868a9654c2626491b6b21306fb167f))
* **global:** cache include{env} beside the binary on cold fetch ([3a7b98f](https://github.com/understory-io/forest/commit/3a7b98f82aba0636da08ab9b16a0757e64018c00))
* **global:** inject include{env} defaults when running a tool ([119d59a](https://github.com/understory-io/forest/commit/119d59ac7eb4c56885fc9c8e1395088eb3d0f833))
* **global:** per-tool env override in user config (forest.cue) ([37881dc](https://github.com/understory-io/forest/commit/37881dc326ead1d501475f016b83843b09a2aa1b))
* **global:** pure resolve_injection for tool env precedence ([492187c](https://github.com/understory-io/forest/commit/492187c904f0d2b3938fbfa85ee4862326ad2ccf))
* **manifest:** parse include{env} block with name/value validators ([8b2c46f](https://github.com/understory-io/forest/commit/8b2c46f4153220dd044cdaf6f5b52478469521f1))
* **manifest:** pure cores for version immutability (groundwork) ([0afc819](https://github.com/understory-io/forest/commit/0afc81939a750467209ade4d3beea302261c4012))
* **publish:** emit include{env} into the component manifest ([de89613](https://github.com/understory-io/forest/commit/de89613a8c84ef18a13e590110661881f36ff327))
* **sdk:** #ForestInclude with env on #ForestComponent (CUE) ([40eb43f](https://github.com/understory-io/forest/commit/40eb43f8a855dfcb7c1767698ffe04e8969da14a))

## [0.1.14](https://github.com/understory-io/forest/compare/v0.1.13...v0.1.14) (2026-06-17)


### Features

* **cli:** forest organisation oauth-app commands ([#65](https://github.com/understory-io/forest/issues/65)) ([4771843](https://github.com/understory-io/forest/commit/4771843cb50c59b7180764f23880cfce1ede80d2))
* **oauth:** OAuth 2.0 + OIDC applications ("Sign in with Forest") ([#63](https://github.com/understory-io/forest/issues/63)) ([51dc589](https://github.com/understory-io/forest/commit/51dc589486c527320315feebcc8f3746b5a533db))

## [0.1.13](https://github.com/understory-io/forest/compare/v0.1.12...v0.1.13) (2026-06-11)


### Features

* **forage:** GitHub-style single-URL permission model for component pages ([#62](https://github.com/understory-io/forest/issues/62)) ([a1ecfe6](https://github.com/understory-io/forest/commit/a1ecfe65f8b700206713a22fec2cd4207dc0f7ee))
* **forest-server:** DATA-255 persist terraform state in postgres ([#59](https://github.com/understory-io/forest/issues/59)) ([d475cb9](https://github.com/understory-io/forest/commit/d475cb94624b2e5041da2380342f248824d525a5))
* harden forest publish — transactional, agnostic, observable ([#61](https://github.com/understory-io/forest/issues/61)) ([a4e59bc](https://github.com/understory-io/forest/commit/a4e59bc22c3e9acb8785d572a462ebd55eb312a9))

## [0.1.12](https://github.com/understory-io/forest/compare/v0.1.11...v0.1.12) (2026-05-28)


### Features

* **auth:** block SSO disconnect when it would leave no sign-in method ([#52](https://github.com/understory-io/forest/issues/52)) ([dc4d08a](https://github.com/understory-io/forest/commit/dc4d08ac48f2495d222764dac54969afe823d8ce))
* **cli:** forest release show — release detail view with logs (DATA-259) ([#58](https://github.com/understory-io/forest/issues/58)) ([a900947](https://github.com/understory-io/forest/commit/a90094713cd68a2f361fef9be4e4875916275a7b))
* **forest,forage:** DATA-252 auto-invite members by DNS-verified email domain ([#54](https://github.com/understory-io/forest/issues/54)) ([020ee60](https://github.com/understory-io/forest/commit/020ee605d57c836fd84cda8974ad7bcb4a8cd8dd))
* **forest:** add terminal shortcuts for common subcommands ([#50](https://github.com/understory-io/forest/issues/50)) ([e13469a](https://github.com/understory-io/forest/commit/e13469a4dc15a115212b516ca5af658aec48dde2))
* update readme ([fa76504](https://github.com/understory-io/forest/commit/fa76504e6f0fe5cf18adacd8701d7680e6cf04b2))


### Bug Fixes

* **forage:** preserve device-login intent through sign-in / sign-up (DATA-251) ([#53](https://github.com/understory-io/forest/issues/53)) ([3cec587](https://github.com/understory-io/forest/commit/3cec5876af15d694552d60fcfa71b1325d56dac9))
* **forage:** preserve org context when navigating nav items ([#51](https://github.com/understory-io/forest/issues/51)) ([6cd7230](https://github.com/understory-io/forest/commit/6cd723027c2af78b201493b9b3513b21a0e8b7eb))
* **forage:** restyle auto-invite banner so it renders in dark mode ([#56](https://github.com/understory-io/forest/issues/56)) ([78ac685](https://github.com/understory-io/forest/commit/78ac6856a77feebf801f7f418be1235da76d84b3))
* **forage:** scope /components catalog to public-only via dedicated RPCs ([#48](https://github.com/understory-io/forest/issues/48)) ([2f496be](https://github.com/understory-io/forest/commit/2f496be2f03fdcd647545436dff2c32788f02670))
* **forage:** show auto-invite banner on the no-orgs onboarding page ([#55](https://github.com/understory-io/forest/issues/55)) ([3372c47](https://github.com/understory-io/forest/commit/3372c472e7a84d75f661578b26df030a2de4d971))
* **forage:** show release swimlane when project has no components ([#57](https://github.com/understory-io/forest/issues/57)) ([2931807](https://github.com/understory-io/forest/commit/29318070c2988079a06b721a8f46b94990b6ae49))

## [0.1.11](https://github.com/understory-io/forest/compare/v0.1.10...v0.1.11) (2026-05-27)


### Features

* rename Forage UI to Forest; move API to api.forest.understory.sh ([#45](https://github.com/understory-io/forest/issues/45)) ([06e584f](https://github.com/understory-io/forest/commit/06e584f9db6c9c5ae1c036bd6db0903015593e8f))

## [0.1.10](https://github.com/understory-io/forest/compare/v0.1.9...v0.1.10) (2026-05-22)


### Features

* **install:** default to ~/.local/bin; auto-add to PATH ([#39](https://github.com/understory-io/forest/issues/39)) ([bcb36c0](https://github.com/understory-io/forest/commit/bcb36c04d7656195e4e19b66066923d88cc860f9))
* reduce readme ([9da3d88](https://github.com/understory-io/forest/commit/9da3d88d97f3f6f00fca6c3977538efc0f9d26c4))


### Bug Fixes

* **forage:** /device — drop dark: variants that fight the palette remap ([#44](https://github.com/understory-io/forest/issues/44)) ([441e720](https://github.com/understory-io/forest/commit/441e720c88458da1de6397ef1935ccb345202f14))
* **forage:** landing-page polish — dark code block + drop 3 cards & CTAs ([#42](https://github.com/understory-io/forest/issues/42)) ([2a36721](https://github.com/understory-io/forest/commit/2a36721d0800d0c95c426b4a0ff44b8ab4a5c936))

## [0.1.9](https://github.com/understory-io/forest/compare/v0.1.8...v0.1.9) (2026-05-22)


### Bug Fixes

* **forage:** friendlier device-login errors + dark mode + ANSI hyperlink + tighter component header ([#32](https://github.com/understory-io/forest/issues/32)) ([53961de](https://github.com/understory-io/forest/commit/53961de2236643db75eb8c74f7b809bcb754ae49))

## [0.1.8](https://github.com/understory-io/forest/compare/v0.1.7...v0.1.8) (2026-05-21)


### Features

* **forage:** /device approval route for forest CLI web login ([#30](https://github.com/understory-io/forest/issues/30)) ([ee7ed88](https://github.com/understory-io/forest/commit/ee7ed88459df9f3f39171100ac4491e52b1108ff))

## [0.1.7](https://github.com/understory-io/forest/compare/v0.1.6...v0.1.7) (2026-05-21)


### Features

* **forest:** auto-sync shims after `global add` (+ --no-sync opt-out) ([#18](https://github.com/understory-io/forest/issues/18)) ([1895726](https://github.com/understory-io/forest/commit/1895726ecdd2525ac59ac7bc85c634c7e30a9df7))
* **forest:** bootstrap cue on first use ([#21](https://github.com/understory-io/forest/issues/21)) ([e208ae4](https://github.com/understory-io/forest/commit/e208ae47bf745080e4ec91338520631d5056cea8))
* **forest:** web/device login flow for `forest auth login` ([#23](https://github.com/understory-io/forest/issues/23)) ([4bc31ff](https://github.com/understory-io/forest/commit/4bc31ffada410c80c4abf87e2eb43d52db4e24ff))

## [0.1.6](https://github.com/understory-io/forest/compare/v0.1.5...v0.1.6) (2026-05-20)


### Features

* **forest:** gate context banner to mutations on non-default contexts ([7fcd28e](https://github.com/understory-io/forest/commit/7fcd28e3e45d180ef87e40ce5f1435f7bd837486))
* prebuilt upload mode + SDK update + per-version shape ([#15](https://github.com/understory-io/forest/issues/15)) ([928af13](https://github.com/understory-io/forest/commit/928af13da62e8528b1ba2612eb33f00ebc83bc9a))

## [0.1.5](https://github.com/understory-io/forest/compare/v0.1.4...v0.1.5) (2026-05-20)


### Features

* **forest:** link release notes in the auto-nag message ([d535e66](https://github.com/understory-io/forest/commit/d535e6630bc74395a3c0043b54bb5371a2b5f6cd))

## [0.1.4](https://github.com/understory-io/forest/compare/v0.1.3...v0.1.4) (2026-05-20)


### Bug Fixes

* **forest:** clarify gh-release-download error path ([af1a1fa](https://github.com/understory-io/forest/commit/af1a1faf8c987c2259d9d5d37c61212f65fee242))

## [0.1.3](https://github.com/understory-io/forest/compare/v0.1.2...v0.1.3) (2026-05-20)


### Features

* **forest:** FOREST_PROFILE install-time context + active-context banner + CUE_REGISTRY derivation ([f3b489e](https://github.com/understory-io/forest/commit/f3b489e7d29223743ef9168ac9500b81f2b20d21))
* **forest:** self-update via `forest self update` + auto-nag ([b3bccb5](https://github.com/understory-io/forest/commit/b3bccb5431da5c928423bf4ac90516e918b24538))


### Bug Fixes

* **forest:** portable sha256 check (Linux \`sha256sum\` + macOS \`shasum\`) ([7822860](https://github.com/understory-io/forest/commit/7822860c04cdcba8efe72f1e1802e203b3ca8a53))

## [0.1.2](https://github.com/understory-io/forest/compare/v0.1.1...v0.1.2) (2026-05-20)


### Features

* release ([24b2ef2](https://github.com/understory-io/forest/commit/24b2ef241c8510549def87b9c56e56db45d5063d))

## [0.1.1](https://github.com/understory-io/forest/compare/v0.1.0...v0.1.1) (2026-05-20)


### Features

* add all ([fe9d192](https://github.com/understory-io/forest/commit/fe9d19265ceea9a9fc4744ff7b41fdf477d8176e))
* bogus ([d3a2686](https://github.com/understory-io/forest/commit/d3a26865edc645c76d3f5bb7ce0d080ec3394da7))
* bogus ([11fda03](https://github.com/understory-io/forest/commit/11fda03a662f2ba1c46008a9447c49d80cf921e3))
* bogus commit ([b1083f7](https://github.com/understory-io/forest/commit/b1083f7638309a80454439b1038c30024f464956))
* **forest,forage:** project description + blessed metadata (spec 009) ([6c6b467](https://github.com/understory-io/forest/commit/6c6b4675ac81df41b1b02e9995742f0bd310db84))
* **forest,forage:** projects.readme RPC + project Components tab + UI polish ([e78111a](https://github.com/understory-io/forest/commit/e78111ac49acdaf8458be9ff1fbb6d2f32849732))
* **forest:** tag contrib components with description + metadata, ship CUE READMEs ([54d7667](https://github.com/understory-io/forest/commit/54d766759d16eee0b6ee1fcd681483cd26e30ccd))
* move all files into folders ([ff84f39](https://github.com/understory-io/forest/commit/ff84f39ae16530edd391568386714cf7e7edc9c6))
* refine the projects and details view ([6ef2332](https://github.com/understory-io/forest/commit/6ef2332143177dc6ef5ce426cf9b0d95fa59f3a9))
* sign ([d6539e8](https://github.com/understory-io/forest/commit/d6539e8ed1a52683899d7946e6ec11b0ff104da4))
* sign ([5f38e38](https://github.com/understory-io/forest/commit/5f38e3855fd4e8d92897a45ea89d6bc8200805d7))
* test again ([d7fb2b0](https://github.com/understory-io/forest/commit/d7fb2b0c68dce37c504f1dcfd94c5a6c9c3d41ad))


### Bug Fixes

* **ci:** point release-please at forest leaf crate ([c61f4af](https://github.com/understory-io/forest/commit/c61f4afc2db55357ea7f9007a8f86ecbadf86f29))
