# Changelog

## [0.4.0](https://github.com/AntonioVentilii/icdc-core/compare/v0.3.1...v0.4.0) (2026-12-13)


### ⚠ BREAKING CHANGES

* **clearing:** `SettlementError` loses `SolvencyViolation` and gains `PositionWithoutAccount` and `SeriesNotFound`; `get_funds` returns the Treasury only; `TradeError`, `ReassignAccountError` and `TransferRejection` gain `DefaultFundAccount`; `EventType` gains `DefaultCovered` and `LossShared`; the pending actions gain `ChangeDefaultFundParams`; `SettlementPlan` gains two optional fields.

### Features

* **clearing:** settlement goes through the default waterfall, on a default fund held as a clearing account ([#209](https://github.com/AntonioVentilii/icdc-core/issues/209)) ([c6b7b86](https://github.com/AntonioVentilii/icdc-core/commit/c6b7b863a07e2f92fe611ea95a8a9715a843b3bb))


### Continuous Integration

* **checks:** key the cargo caches on every Cargo.toml too ([#228](https://github.com/AntonioVentilii/icdc-core/issues/228)) ([5691385](https://github.com/AntonioVentilii/icdc-core/commit/569138541c9fcd88b996d88439e24db89fb19f07))
* **checks:** run the format job with a read-only token ([#226](https://github.com/AntonioVentilii/icdc-core/issues/226)) ([f879e5d](https://github.com/AntonioVentilii/icdc-core/commit/f879e5dedf493ebb42c5e4cc47445d9a0a77d092))

## [0.3.1](https://github.com/AntonioVentilii/icdc-core/compare/v0.3.0...v0.3.1) (2026-12-13)


### Bug Fixes

* **scripts:** extract the text of a calendar page as a browser reads it ([#219](https://github.com/AntonioVentilii/icdc-core/issues/219)) ([32112ba](https://github.com/AntonioVentilii/icdc-core/commit/32112baafe6eb974bb54db7fe14274d1c0f8d5c0))


### Code Refactoring

* **clearing:** say why the unused EVM pieces are kept ([#218](https://github.com/AntonioVentilii/icdc-core/issues/218)) ([b8eaf70](https://github.com/AntonioVentilii/icdc-core/commit/b8eaf70a2d19c52e8edc75d10f1d817b24ded83a))
* **clearing:** write the payoff bound of a price once ([#220](https://github.com/AntonioVentilii/icdc-core/issues/220)) ([48a553f](https://github.com/AntonioVentilii/icdc-core/commit/48a553ff327c99964e354f22630f0a82c33e13a0))


### Documentation

* **ai:** point to each ratchet's baseline in place of repeating it ([#221](https://github.com/AntonioVentilii/icdc-core/issues/221)) ([e74d910](https://github.com/AntonioVentilii/icdc-core/commit/e74d91051a4e00b2251df26cc769ca763a05e49b))
* **ai:** say that an en dash range passes the dash lint ([#222](https://github.com/AntonioVentilii/icdc-core/issues/222)) ([777815a](https://github.com/AntonioVentilii/icdc-core/commit/777815a8143ab1823c987e78ee6e4af815daf0ea))


### Build System

* **index:** poll the ledger every 60 seconds ([#213](https://github.com/AntonioVentilii/icdc-core/issues/213)) ([390aa23](https://github.com/AntonioVentilii/icdc-core/commit/390aa23d4f8bbaac57cc6b6a5d9877d6b816b863))


### Continuous Integration

* **checks:** commit formatting fixes in the format job ([#211](https://github.com/AntonioVentilii/icdc-core/issues/211)) ([b144b6e](https://github.com/AntonioVentilii/icdc-core/commit/b144b6e68afc234fb3ec09a87f06c5ba9c62c19d))


### Miscellaneous Chores

* **cargo-deps:** bump the ic-cdk-kit group with 2 updates ([#215](https://github.com/AntonioVentilii/icdc-core/issues/215)) ([1226843](https://github.com/AntonioVentilii/icdc-core/commit/1226843bb6c66a848b08b4c4d5875f95275fb5f0))
* **npm-deps-dev:** bump jscpd from 5.4.2 to 5.4.3 ([#217](https://github.com/AntonioVentilii/icdc-core/issues/217)) ([5ffd8a5](https://github.com/AntonioVentilii/icdc-core/commit/5ffd8a5ffbdb8cf9c71c0be95c383ebffcbc34e5))
* **npm-deps-dev:** bump prettier from 3.9.10 to 3.10.1 ([#216](https://github.com/AntonioVentilii/icdc-core/issues/216)) ([a5cec31](https://github.com/AntonioVentilii/icdc-core/commit/a5cec3180e3f7b70b78261a32df3bb6e96d31d29))

## [0.3.0](https://github.com/AntonioVentilii/icdc-core/compare/v0.2.0...v0.3.0) (2026-12-09)


### ⚠ BREAKING CHANGES

* **clearing,registry:** the clearing's Candid interface replaces `freeze_position_for_transfer` with `start_position_transfer`, changes the argument and the result of `accept_position_transfer`, and adds variants to `TradeError`, `SettlementError` and `EventType`.
* **clearing:** `TradeError` gains the variant `QuantityExceedsMaximum`, returned by the trade endpoints for a quantity above `10^18` contracts; clients that decode `TradeError` need the new variant. `MigrationError` gains the variant `SourceStateChanged`, returned by `migrate_domain` when the source domain holds less than its plan recorded.
* **clearing:** the Candid variants `RiskError` and `PendingActionKindView` gain cases (`StressEntryNotFound`; `RemoveStressScenario`, `RemoveStressedPeriod`). Clients that decode the answers of the risk endpoints or of `list_pending_actions` have to know them.
* **clearing,minter:** the minter's `MintParams` requires `request_key` and `created_at_time_ns`; the clearing adds variants to returned types (`TransferUnresolved`, `DepositIdInUse`, `AlreadyPaid`, `AssetNotFound`, `AssetError::TransferExpired`, `AssetError::LedgerHistoryUnsupported`, `EventType::Redeemed`) and `cancel_fund_withdrawal` now calls the ledger.
* **clearing:** `TradeError` gains the variant `ShortOptionRequiresMarginEngine`, returned by `submit_limit_order`, `submit_market_order`, `submit_matched_trade`, `freeze_position_for_transfer` and `accept_position_transfer`; `freeze_position_for_transfer` returns `FreezePositionForTransferResult` instead of `opt PositionProof`.
* **clearing:** `PendingActionKindView`, returned by `list_pending_actions`, gains the variants `ChangeMoneyMarketRate` and `ChangeMarkParams`; a client that decodes it strictly must be regenerated.
* **clearing:** deleveraging-only mode while a price index is stale ([#194](https://github.com/AntonioVentilii/icdc-core/issues/194))

### Features

* **clearing,minter:** idempotent ledger transfers, resolved against the ledger's history ([#207](https://github.com/AntonioVentilii/icdc-core/issues/207)) ([49fb836](https://github.com/AntonioVentilii/icdc-core/commit/49fb83657415435cce809635db18a2c556a79e97))
* **clearing,registry:** novation moves positions between clearings with their margin ([#206](https://github.com/AntonioVentilii/icdc-core/issues/206)) ([b6c649f](https://github.com/AntonioVentilii/icdc-core/commit/b6c649f77ec9ee3964daa4aee3b46601dbaedd61))
* **clearing:** checked amounts and quantities on every money path ([#205](https://github.com/AntonioVentilii/icdc-core/issues/205)) ([b7e7319](https://github.com/AntonioVentilii/icdc-core/commit/b7e73195242007c81f544d92b5c4c1901430e079))
* **clearing:** deleveraging-only mode while a price index is stale ([#194](https://github.com/AntonioVentilii/icdc-core/issues/194)) ([a9bcb5b](https://github.com/AntonioVentilii/icdc-core/commit/a9bcb5b271f2c8fb4d406b9c76f66b4b6667f121))
* **clearing:** fixed-point option maths for marks (exp, normal distribution, Black-76, implied volatility) ([#200](https://github.com/AntonioVentilii/icdc-core/issues/200)) ([233d095](https://github.com/AntonioVentilii/icdc-core/commit/233d0957888fd547bbd6caebde0f12360b81c7c0))
* **clearing:** marks of Linear and option series, published by get_marks ([#202](https://github.com/AntonioVentilii/icdc-core/issues/202)) ([c8eb007](https://github.com/AntonioVentilii/icdc-core/commit/c8eb00758d92f7b40aa94baa70b8414b3971c9c8))
* **clearing:** options on the margin model ([#203](https://github.com/AntonioVentilii/icdc-core/issues/203)) ([def05c2](https://github.com/AntonioVentilii/icdc-core/commit/def05c24740db67d671c628f3aedba2d2da086b3))
* **clearing:** stress library, scenarios and stressed periods per underlying ([#204](https://github.com/AntonioVentilii/icdc-core/issues/204)) ([17008c1](https://github.com/AntonioVentilii/icdc-core/commit/17008c1058e4724313c91536688c480d54f16bab))


### Code Refactoring

* **clearing:** remove two functions nothing calls ([#170](https://github.com/AntonioVentilii/icdc-core/issues/170)) ([ac270dd](https://github.com/AntonioVentilii/icdc-core/commit/ac270dd1ea36fa6f3f112f3153043b75500c4754))
* **registry:** move the unit tests of api/series.rs into api/series/tests.rs ([#166](https://github.com/AntonioVentilii/icdc-core/issues/166)) ([a96ad4b](https://github.com/AntonioVentilii/icdc-core/commit/a96ad4bc8a63dc87c57ea3f2634d322574b40ece))
* **shared,clearing,registry,minter:** keep the two common guards once, in shared ([#164](https://github.com/AntonioVentilii/icdc-core/issues/164)) ([d5005d4](https://github.com/AntonioVentilii/icdc-core/commit/d5005d4edb16e6a10708848ad4431fc8e83287c0))


### Documentation

* **ai:** keep the code standard in this repository ([#199](https://github.com/AntonioVentilii/icdc-core/issues/199)) ([e66eb5a](https://github.com/AntonioVentilii/icdc-core/commit/e66eb5a5a38edbd49eac7d528ba66717db87f4b3))


### Build System

* **scripts:** stop build.sh on the first error ([#197](https://github.com/AntonioVentilii/icdc-core/issues/197)) ([5966266](https://github.com/AntonioVentilii/icdc-core/commit/5966266d99003c32ea290c9f9adfa8f99c2c5328))


### Continuous Integration

* **checks:** require breaking-change marker on incompatible candid changes ([#108](https://github.com/AntonioVentilii/icdc-core/issues/108)) ([abd8c89](https://github.com/AntonioVentilii/icdc-core/commit/abd8c8990cf728a6917fd565a6a48912feb771a8))
* **deploy:** name Candid breaks before deploying and report failed deploys ([#208](https://github.com/AntonioVentilii/icdc-core/issues/208)) ([4098575](https://github.com/AntonioVentilii/icdc-core/commit/4098575c5949028f08f7fcb93972ca601edcccfd))
* **lint:** reject the en dash only as a break, keep en dash ranges ([#169](https://github.com/AntonioVentilii/icdc-core/issues/169)) ([0f2b7d2](https://github.com/AntonioVentilii/icdc-core/commit/0f2b7d2a7b87b673a8f00c424c88a115469b4f32))
* **tests:** cancel superseded test runs outside main ([#196](https://github.com/AntonioVentilii/icdc-core/issues/196)) ([67eff62](https://github.com/AntonioVentilii/icdc-core/commit/67eff62df435546f59422eb388c5653016f168ce))
* **tests:** run the integration suite in four parallel slices ([#201](https://github.com/AntonioVentilii/icdc-core/issues/201)) ([df2d152](https://github.com/AntonioVentilii/icdc-core/commit/df2d152e0e58b704579ec773de5853314ec6b615))


### Tests

* **clearing:** start each integration test from a saved one-subnet fixture ([#195](https://github.com/AntonioVentilii/icdc-core/issues/195)) ([a210796](https://github.com/AntonioVentilii/icdc-core/commit/a210796ae850984a8c1f5f3b8e0a2ef6b90605ce))

## [0.2.0](https://github.com/AntonioVentilii/icdc-core/compare/v0.1.11...v0.2.0) (2026-12-06)


### ⚠ BREAKING CHANGES

* **clearing:** price index per underlying from the Exchange Rate Canister ([#193](https://github.com/AntonioVentilii/icdc-core/issues/193))

### Features

* **clearing:** margin model phase 1 (risk roles, bounds, timelock, price history, volatility) ([#159](https://github.com/AntonioVentilii/icdc-core/issues/159)) ([bfb0bf1](https://github.com/AntonioVentilii/icdc-core/commit/bfb0bf14f83f4a007ee57ef6a5770c732ad80781))
* **clearing:** price index per underlying from the Exchange Rate Canister ([#193](https://github.com/AntonioVentilii/icdc-core/issues/193)) ([de897af](https://github.com/AntonioVentilii/icdc-core/commit/de897af9d4820015f3a0497883dbebd1079ce18c))


### Continuous Integration

* **lint:** lint every workspace crate, shared included ([#167](https://github.com/AntonioVentilii/icdc-core/issues/167)) ([0d86ecd](https://github.com/AntonioVentilii/icdc-core/commit/0d86ecd18595d97ad597d957a1a1a4365d90fec9))


### Miscellaneous Chores

* **github-actions:** bump actions/create-github-app-token from 3.2.0 to 3.3.0 ([#173](https://github.com/AntonioVentilii/icdc-core/issues/173)) ([7944ebd](https://github.com/AntonioVentilii/icdc-core/commit/7944ebdfea565bcac02ddf87231c8f9662af5e90))

## [0.1.11](https://github.com/AntonioVentilii/icdc-core/compare/v0.1.10...v0.1.11) (2026-12-03)


### Bug Fixes

* **ci:** stop cargo-binstall hanging in Prepare on GitHub API rate limits ([#191](https://github.com/AntonioVentilii/icdc-core/issues/191)) ([ce81efa](https://github.com/AntonioVentilii/icdc-core/commit/ce81efa56e8cee21d5c1a9bf1e0a97c0a9bbf219))


### Miscellaneous Chores

* **npm-deps-dev:** bump prettier from 3.9.6 to 3.9.10 ([#175](https://github.com/AntonioVentilii/icdc-core/issues/175)) ([5f30cfd](https://github.com/AntonioVentilii/icdc-core/commit/5f30cfdd97e289560e572ad5c440f1f995bb3763))

## [0.1.10](https://github.com/AntonioVentilii/icdc-core/compare/v0.1.9...v0.1.10) (2026-12-02)


### Features

* **clearing:** aggregate query for per-principal total equity in a domain ([#187](https://github.com/AntonioVentilii/icdc-core/issues/187)) ([ca6db95](https://github.com/AntonioVentilii/icdc-core/commit/ca6db956a13b2c2ca1c503818e470c2fc59dc46c))
* **clearing:** refund a withdrawal only when the ledger proves nothing moved ([#184](https://github.com/AntonioVentilii/icdc-core/issues/184)) ([06dc937](https://github.com/AntonioVentilii/icdc-core/commit/06dc937c8d238ce7ef625825ac168a6fda742cb9))
* **clearing:** resend withdrawal transfers that failed in transit ([#185](https://github.com/AntonioVentilii/icdc-core/issues/185)) ([b163940](https://github.com/AntonioVentilii/icdc-core/commit/b16394092983aeabe9ea068936370367dd35c247))
* **clearing:** serialise custody operations on the same key across awaits ([#183](https://github.com/AntonioVentilii/icdc-core/issues/183)) ([3fd977d](https://github.com/AntonioVentilii/icdc-core/commit/3fd977d8ae5109b51668cc77d7e6e5ac31c1ad74))
* **registry,clearing:** per-engine order size bounds and share cost floor ([#188](https://github.com/AntonioVentilii/icdc-core/issues/188)) ([4855200](https://github.com/AntonioVentilii/icdc-core/commit/4855200a09103e522f763929abdaa39b3f8692eb))


### Documentation

* **ai:** point to rule 3 of the standard for parallel PRs ([#171](https://github.com/AntonioVentilii/icdc-core/issues/171)) ([c965000](https://github.com/AntonioVentilii/icdc-core/commit/c9650001be83b035a306545a38a0e6bd848bf343))


### Miscellaneous Chores

* **cargo-deps:** bump candid from 0.10.37 to 0.10.39 ([#178](https://github.com/AntonioVentilii/icdc-core/issues/178)) ([3cb3a39](https://github.com/AntonioVentilii/icdc-core/commit/3cb3a39d55eadc6aef2c72530c9e1002f21d1268))
* **cargo-deps:** bump sha2 from 0.11.0 to 0.11.1 ([#176](https://github.com/AntonioVentilii/icdc-core/issues/176)) ([d23b8d9](https://github.com/AntonioVentilii/icdc-core/commit/d23b8d9dabc97bce2acb511eca3b127078f308e7))

## [0.1.9](https://github.com/AntonioVentilii/icdc-core/compare/v0.1.8...v0.1.9) (2026-11-29)


### Features

* **clearing,registry,shared:** add Linear payoff (bounded forwards/NDF) ([#86](https://github.com/AntonioVentilii/icdc-core/issues/86)) ([577c394](https://github.com/AntonioVentilii/icdc-core/commit/577c39450d289c2172e367233c73b0edc57a0907))
* **clearing:** admin_reassign_account to move a clearing account between principals ([#128](https://github.com/AntonioVentilii/icdc-core/issues/128)) ([103ba5c](https://github.com/AntonioVentilii/icdc-core/commit/103ba5c4316fea037e21753f28cf3365ad334292))


### Bug Fixes

* **build:** run cargo-sort before the parallel formatters ([#135](https://github.com/AntonioVentilii/icdc-core/issues/135)) ([47594bd](https://github.com/AntonioVentilii/icdc-core/commit/47594bd6fbf1a3b84111c4478d4b933d36a02ddc))
* **clearing:** forbid administrative withdrawals from the insurance fund ([#158](https://github.com/AntonioVentilii/icdc-core/issues/158)) ([b492c5d](https://github.com/AntonioVentilii/icdc-core/commit/b492c5d9f44435e4e6dba716b665e3744bfdffb6))


### Code Refactoring

* **clearing:** remove the empty placeholder modules in api/general and api/metrics ([#163](https://github.com/AntonioVentilii/icdc-core/issues/163)) ([1458232](https://github.com/AntonioVentilii/icdc-core/commit/145823274d9617187e1baa979d2a504d77752290))
* **shared,clearing:** generate the From&lt;Result&gt; impls of result enums with one macro ([#165](https://github.com/AntonioVentilii/icdc-core/issues/165)) ([ef934a4](https://github.com/AntonioVentilii/icdc-core/commit/ef934a4f974e52016bd83ff72d6581dc7d45ef5b))


### Documentation

* **ai:** adopt the agent docs standard ([#160](https://github.com/AntonioVentilii/icdc-core/issues/160)) ([02dce52](https://github.com/AntonioVentilii/icdc-core/commit/02dce529bec9d63492a771fa4dd478338ceb994e))


### Continuous Integration

* **cache:** key cargo caches on inputs and save from main only ([#134](https://github.com/AntonioVentilii/icdc-core/issues/134)) ([333c261](https://github.com/AntonioVentilii/icdc-core/commit/333c2611b43eae168affadd1cba1c694576e27c5))
* **deploy:** record installed module hashes ([#144](https://github.com/AntonioVentilii/icdc-core/issues/144)) ([cfee36b](https://github.com/AntonioVentilii/icdc-core/commit/cfee36b23350d645feb423cba0ca93e8b420615d))
* **lint:** add quality ratchets set at today's baseline ([#161](https://github.com/AntonioVentilii/icdc-core/issues/161)) ([665475f](https://github.com/AntonioVentilii/icdc-core/commit/665475fa48ed3f3307307227acf18129bcad3184))
* **lint:** bump cargo-sort from 1.0.9 to 2.1.4 ([#153](https://github.com/AntonioVentilii/icdc-core/issues/153)) ([0ce33eb](https://github.com/AntonioVentilii/icdc-core/commit/0ce33eb4b2029337dc5903cc03ed6988b191be3b))
* **lint:** reject en dashes too and remove the ones in the repo ([#168](https://github.com/AntonioVentilii/icdc-core/issues/168)) ([33ed72d](https://github.com/AntonioVentilii/icdc-core/commit/33ed72d86418ddaa73daca4fbb1eb9984647f7fa))
* **setup:** build binstall fallbacks with --locked ([#146](https://github.com/AntonioVentilii/icdc-core/issues/146)) ([9dbe0b0](https://github.com/AntonioVentilii/icdc-core/commit/9dbe0b088132d1dd5e32251adab659f05d1766d6))
* **workflows:** pass client-id to create-github-app-token ([#145](https://github.com/AntonioVentilii/icdc-core/issues/145)) ([d5c3222](https://github.com/AntonioVentilii/icdc-core/commit/d5c32228e57de906071e9a2118f14ee8e556d62b))


### Miscellaneous Chores

* **cargo-deps-dev:** bump pocket-ic from 15.0.0 to 16.1.0 ([#152](https://github.com/AntonioVentilii/icdc-core/issues/152)) ([eb12b23](https://github.com/AntonioVentilii/icdc-core/commit/eb12b231e686dd89ba4c54317e4df233c4849aef))
* **cargo-deps:** bump candid from 0.10.26 to 0.10.35 ([#124](https://github.com/AntonioVentilii/icdc-core/issues/124)) ([6186cdb](https://github.com/AntonioVentilii/icdc-core/commit/6186cdba6d8206e23273983966b692185092b360))
* **cargo-deps:** bump pocket-ic from 13.0.0 to 15.0.0 ([#123](https://github.com/AntonioVentilii/icdc-core/issues/123)) ([771f850](https://github.com/AntonioVentilii/icdc-core/commit/771f85024734aeeb53363e4cc49c4388deb6d990))
* **cargo-deps:** bump quinn-proto from 0.11.14 to 0.11.18 ([#120](https://github.com/AntonioVentilii/icdc-core/issues/120)) ([d412507](https://github.com/AntonioVentilii/icdc-core/commit/d41250741f2f8f9eca8eff6f9f33a9f7a4e18d48))
* **cargo-deps:** bump rustls from 0.23.37 to 0.23.46 ([#147](https://github.com/AntonioVentilii/icdc-core/issues/147)) ([67f789e](https://github.com/AntonioVentilii/icdc-core/commit/67f789e6ee8a945c68281297f2ebaa5e7d8e6686))
* **cargo-deps:** bump serde from 1.0.228 to 1.0.229 ([#131](https://github.com/AntonioVentilii/icdc-core/issues/131)) ([bcc0fe0](https://github.com/AntonioVentilii/icdc-core/commit/bcc0fe0b7e70a1a59916265c3ed8cab4d091b22e))
* **github-actions:** bump actions/cache/restore from 5.0.5 to 6.1.0 ([#115](https://github.com/AntonioVentilii/icdc-core/issues/115)) ([7223034](https://github.com/AntonioVentilii/icdc-core/commit/72230345c91c578e8e2201d00daaa3ac80aed83d))
* **github-actions:** bump actions/cache/save from 5.0.5 to 6.1.0 ([#117](https://github.com/AntonioVentilii/icdc-core/issues/117)) ([8af349c](https://github.com/AntonioVentilii/icdc-core/commit/8af349c34fc0d0755d5daede417568f3a4ebed48))
* **github-actions:** bump actions/checkout from 7.0.0 to 7.0.1 ([#129](https://github.com/AntonioVentilii/icdc-core/issues/129)) ([cff2b40](https://github.com/AntonioVentilii/icdc-core/commit/cff2b40ce631ed061e19f080534da977abe43380))
* **github-actions:** bump actions/setup-node from 4.3.0 to 7.1.0 ([#148](https://github.com/AntonioVentilii/icdc-core/issues/148)) ([aeb7370](https://github.com/AntonioVentilii/icdc-core/commit/aeb7370e7f565263602d8b8417b4d04bce980a0f))
* **github-actions:** bump dorny/paths-filter from 3.0.2 to 4.0.3 ([#149](https://github.com/AntonioVentilii/icdc-core/issues/149)) ([be12a9e](https://github.com/AntonioVentilii/icdc-core/commit/be12a9e810394d4f0c8886ac944a5bc71dda53fd))
* **github-actions:** bump EndBug/add-and-commit from 9.1.4 to 11.1.1 ([#150](https://github.com/AntonioVentilii/icdc-core/issues/150)) ([0424d36](https://github.com/AntonioVentilii/icdc-core/commit/0424d362dc2e3a81f89c462804b4761c4877c287))
* **github-actions:** bump googleapis/release-please-action from 4.4.0 to 5.0.0 ([#114](https://github.com/AntonioVentilii/icdc-core/issues/114)) ([3a8fa9c](https://github.com/AntonioVentilii/icdc-core/commit/3a8fa9c33ae969d32c4ade77dd0fa76989b22ce6))
* **github-actions:** bump softprops/action-gh-release from 3.0.0 to 3.0.2 ([#126](https://github.com/AntonioVentilii/icdc-core/issues/126)) ([bb7f821](https://github.com/AntonioVentilii/icdc-core/commit/bb7f8210b2d6a53bbdda92684e43b6ca55be2d01))
* **node:** bump Node from 24.11.0 to 26.13.0 ([#151](https://github.com/AntonioVentilii/icdc-core/issues/151)) ([b38dda4](https://github.com/AntonioVentilii/icdc-core/commit/b38dda4aec2ca708fb8857edab760e9f6ea75305))
* **npm-deps-dev:** bump prettier from 3.8.4 to 3.9.6 ([#132](https://github.com/AntonioVentilii/icdc-core/issues/132)) ([040dfae](https://github.com/AntonioVentilii/icdc-core/commit/040dfaeadc1d48afcde414fa02563f0c7e71f6bd))
* **npm-deps-dev:** bump typescript from 6.0.3 to 7.0.2 ([#125](https://github.com/AntonioVentilii/icdc-core/issues/125)) ([87c1871](https://github.com/AntonioVentilii/icdc-core/commit/87c1871b4e4240d44a6b4bf532a7cf35f4924354))
* **repo:** remove em dashes and add a lint guard against them ([#157](https://github.com/AntonioVentilii/icdc-core/issues/157)) ([31814d2](https://github.com/AntonioVentilii/icdc-core/commit/31814d23f774cbcb4252a03c1ca7f99ec170ab17))
* **rust:** bump rust-toolchain from 1.97.1 to 1.98.1 ([#133](https://github.com/AntonioVentilii/icdc-core/issues/133)) ([a78501f](https://github.com/AntonioVentilii/icdc-core/commit/a78501fb0cfd60316b0414168ed792a1bd76b7dc))

## [0.1.8](https://github.com/AntonioVentilii/icdc-core/compare/v0.1.7...v0.1.8) (2026-07-24)


### Features

* **clearing,registry:** batch/filter reads for the resolution solver ([#112](https://github.com/AntonioVentilii/icdc-core/issues/112)) ([5a12d0c](https://github.com/AntonioVentilii/icdc-core/commit/5a12d0cd5d2ff9ee848fcdae46bd0abdf3026a38))


### Bug Fixes

* **clearing:** send explicit fee on ICRC transfers with cached-fee + BadFee retry ([#111](https://github.com/AntonioVentilii/icdc-core/issues/111)) ([7867e15](https://github.com/AntonioVentilii/icdc-core/commit/7867e15e9f052cbf76063e9adff1e259a89db53f))

## [0.1.7](https://github.com/AntonioVentilii/icdc-core/compare/v0.1.6...v0.1.7) (2026-07-22)


### Bug Fixes

* **scripts:** use lowercase echo in ledger/index arg builders ([#107](https://github.com/AntonioVentilii/icdc-core/issues/107)) ([3c4d11d](https://github.com/AntonioVentilii/icdc-core/commit/3c4d11d7fa25bc39109aa6fef672247b2a6cdcd2))

## [0.1.6](https://github.com/AntonioVentilii/icdc-core/compare/v0.1.5...v0.1.6) (2026-07-22)


### Features

* **clearing:** reject new exposure on expired series ([#94](https://github.com/AntonioVentilii/icdc-core/issues/94)) ([6a07969](https://github.com/AntonioVentilii/icdc-core/commit/6a079695a0d3715cf401fa50027b4c5c3b9b2b70))
* **clearing:** reject trades before a series' start_ns ([#93](https://github.com/AntonioVentilii/icdc-core/issues/93)) ([079a86f](https://github.com/AntonioVentilii/icdc-core/commit/079a86fc8b907151dbdf1b40f80c4e489eb0a7ee))
* **shared,registry:** optional start_ns for scheduled series ([#92](https://github.com/AntonioVentilii/icdc-core/issues/92)) ([897c64e](https://github.com/AntonioVentilii/icdc-core/commit/897c64eb5673d44e13ee10985a4ed069a3d744d8))


### Bug Fixes

* **deploy:** deploy via npm scripts in CI ([#100](https://github.com/AntonioVentilii/icdc-core/issues/100)) ([269f7d9](https://github.com/AntonioVentilii/icdc-core/commit/269f7d92759f309693523fe236717bc94f0c806f))


### Continuous Integration

* **checks:** add a scope-required PR title check ([#75](https://github.com/AntonioVentilii/icdc-core/issues/75)) ([c107656](https://github.com/AntonioVentilii/icdc-core/commit/c107656b18a950d0bd82d35659f02daad9451ca2))
* **did:** verify committed Candid (.did) files match generated output ([#95](https://github.com/AntonioVentilii/icdc-core/issues/95)) ([67b37bb](https://github.com/AntonioVentilii/icdc-core/commit/67b37bb17ed50fa852dcddcaa3ce50986f12db87))
* **lint:** cache cargo build for clippy ([#97](https://github.com/AntonioVentilii/icdc-core/issues/97)) ([402103e](https://github.com/AntonioVentilii/icdc-core/commit/402103ec6b361079f52a62af705612f4bc2c7f19))
* **prettier:** ignore release-please generated files ([#99](https://github.com/AntonioVentilii/icdc-core/issues/99)) ([8f981f8](https://github.com/AntonioVentilii/icdc-core/commit/8f981f8251cd501316de362cde88e04d27401a8c))
* **release:** add release-please + auto staging/prod canister deploy ([#96](https://github.com/AntonioVentilii/icdc-core/issues/96)) ([e1579d3](https://github.com/AntonioVentilii/icdc-core/commit/e1579d3cd525a41c97e5e93965c9e0dd25bad062))
* **release:** bump Cargo.toml + Cargo.lock on release ([#101](https://github.com/AntonioVentilii/icdc-core/issues/101)) ([438d3f9](https://github.com/AntonioVentilii/icdc-core/commit/438d3f9f57f76f9c39d182a88afbc800aa21fb76))
* **release:** bump package-lock.json version on release ([#106](https://github.com/AntonioVentilii/icdc-core/issues/106)) ([3c0fb1e](https://github.com/AntonioVentilii/icdc-core/commit/3c0fb1e01c2679a488feca3ecb906644198fe200))


### Miscellaneous Chores

* **cargo-deps:** bump the ic-cdk-kit group with 2 updates ([#89](https://github.com/AntonioVentilii/icdc-core/issues/89)) ([f6216c9](https://github.com/AntonioVentilii/icdc-core/commit/f6216c9c7ef319c0dcbfdda4b9e802e4b1d587a2))
* **github-actions:** bump actions/checkout from 6.0.1 to 7.0.0 ([#90](https://github.com/AntonioVentilii/icdc-core/issues/90)) ([0d99086](https://github.com/AntonioVentilii/icdc-core/commit/0d99086121b3aff7c91ff62577a03e4e2e6dceeb))
* **npm-deps-dev:** bump prettier from 3.8.3 to 3.8.4 ([#88](https://github.com/AntonioVentilii/icdc-core/issues/88)) ([1824554](https://github.com/AntonioVentilii/icdc-core/commit/18245544ab3aca257ade8fa025cafb49b932c42d))
* **rust:** bump rust-toolchain from 1.96.0 to 1.97.1 ([#91](https://github.com/AntonioVentilii/icdc-core/issues/91)) ([ffb15ca](https://github.com/AntonioVentilii/icdc-core/commit/ffb15cac6c237cbb208d95781cc20fb128fe01ca))
