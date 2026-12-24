#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration test helpers fail the test by panicking"
)]

mod account;
mod admin;
mod atomicity;
mod checked_amounts;
mod collateral;
mod default_fund;
mod engine;
mod fork;
mod ledger_history;
mod marks;
mod migration;
mod minter;
mod novation;
mod options;
mod oracle_engine;
mod prices;
mod reassign;
mod risk;
mod settlement;
mod settlement_batches;
mod settlement_exhaustive;
mod setup;
mod stress;
mod trade;
mod trading_rules;
mod utils;
mod vusd;
