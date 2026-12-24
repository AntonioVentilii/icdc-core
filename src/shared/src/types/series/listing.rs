//! Listing series: the filters, the pages and how a page is cut.

use candid::{CandidType, Principal};
use serde::{Deserialize, Serialize};

use super::{PayoffType, Series, SeriesId};
use crate::types::{domain::BalanceDomain, payout::PayoutUnit, price::Price};

/// Parameters for paginating results.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, Default)]
pub struct PaginationParams {
    /// Maximum number of items to return.
    pub limit: Option<u64>,
    /// Return items strictly *after* this series id (exclusive).
    pub cursor: Option<SeriesId>,
}

impl PaginationParams {
    /// Applies cursor-based pagination to the provided iterator.
    ///
    /// The iterator MUST yield items in ascending order of their [`SeriesId`].
    /// This method skips all items up to and including the provided `cursor`,
    /// then takes `limit` items. It returns those items (cloned) and the
    /// **exclusive** cursor for the next page (if any).
    ///
    /// The returned cursor is the [`SeriesId`] of the **last item returned** in
    /// this page, not the first un-returned one. Every resume path treats the
    /// cursor as exclusive (the registry ranges with `Bound::Excluded(cursor)`
    /// and the fallback below skips `id <= cursor`), so handing back the
    /// last-returned id resumes exactly after it, dropping and repeating
    /// nothing. (Returning the first un-returned id here would skip it on the
    /// next call, losing one item per page boundary.) This matches the cursor
    /// convention used by clearing's `backfill_settlement_events` and
    /// `list_settled_series`.
    pub fn apply<'a, I>(params: Option<&Self>, iter: I) -> (Vec<Series>, Option<SeriesId>)
    where
        I: Iterator<Item = (&'a SeriesId, &'a Series)>,
    {
        use core::cmp::min;

        let cursor = params.and_then(|p| p.cursor.as_ref());
        // Default to u64::MAX if no limit is provided ("give them all").
        // Clamp to at least 1: `list_series` forwards user-supplied limits
        // unvalidated, and a limit of 0 would otherwise return an empty page
        // with no cursor, leaving a paging caller stuck with no forward
        // progress. Treat 0 as "smallest meaningful page".
        let limit = usize::try_from(params.and_then(|p| p.limit).unwrap_or(u64::MAX))
            .unwrap_or(usize::MAX)
            .max(1);

        // Pre-allocate the vector with a sensible cap (100) to prevent
        // massive allocations if the requested limit is extremely high.
        let mut items = Vec::with_capacity(min(limit, 100));
        // Id of the last item pushed this page; it becomes the exclusive cursor.
        let mut last_id: Option<&SeriesId> = None;

        // Fallback: Skip items up to the cursor if the caller didn't use a range optimization.
        let mut iter = iter.skip_while(move |(id, _)| cursor.is_some_and(|c| *id <= c));

        // Collect up to 'limit' items for the current page.
        for _ in 0..limit {
            if let Some((id, s)) = iter.next() {
                items.push(s.clone());
                last_id = Some(id);
            } else {
                // Iterator exhausted before reaching the limit: no further page.
                return (items, None);
            }
        }

        // Emit the last-returned id as the next cursor only if at least one more
        // item remains; otherwise this was the final page.
        let next_cursor = iter.next().is_some().then(|| last_id.cloned()).flatten();

        (items, next_cursor)
    }
}

/// Parameters for filtering the list of registered derivative series.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, Default)]
pub struct ListSeriesParams {
    /// Filter by the underlying asset ticker (case-insensitive).
    pub underlying: Option<String>,
    /// Filter by balance domain.
    pub balance_domain: Option<BalanceDomain>,
    /// Filter by the payoff model.
    pub payoff_type: Option<PayoffType>,
    /// Filter by the strike price.
    pub strike: Option<Price>,
    /// Filter by the payout unit.
    pub payout_unit: Option<PayoutUnit>,
    /// Filter by the price oracle identifier (case-insensitive, partial match).
    pub oracle_source: Option<String>,
    /// Filter by the principal identifier of the creator.
    pub creator: Option<Principal>,
    /// Filter by a search term in the title, the description or the series id (case-insensitive,
    /// partial match).
    pub search_term: Option<String>,
    /// When `Some(true)`, exclude series whose `expiry_ns` is at or before the
    /// registry's current time. A series that has not started yet is kept;
    /// `tradeable_now` leaves it out. `Some(false)` and `None` are equivalent and apply
    /// no expiry filtering (the historical behavior).
    ///
    /// The cutoff is the canister's own `time()` evaluated server-side, so the
    /// caller cannot widen the window with a stale or forged clock. This is the
    /// expiry half of the "currently-tradeable" predicate; resolution/settlement
    /// state is owned by the clearing canister and is filtered separately by the
    /// caller (see `clearing.list_settled_series`).
    pub only_unexpired: Option<bool>,
    /// When `Some(true)`, return only series that are inside their trading
    /// window right now: at or past `start_ns` (when set) *and* strictly before
    /// `expiry_ns`. `Some(false)` and `None` apply no filtering.
    ///
    /// This is strictly narrower than [`Self::only_unexpired`], which admits
    /// scheduled series whose start has not arrived yet. `only_unexpired` is
    /// deliberately left alone rather than redefined: callers that already rely
    /// on it keep their exact current results, and a frontend that wants to show
    /// an "upcoming" tab needs both answers, not one merged into the other.
    ///
    /// Like the expiry cutoff, the clock is the canister's own server-side
    /// `time()`.
    pub tradeable_now: Option<bool>,
    /// When `Some(true)`, return only series that are **due for resolution**: at
    /// or past `expiry_ns`, carrying a non-empty resolution clause, and with a
    /// payoff model that has the data required to settle (see
    /// [`Series::has_resolvable_payoff`]). `Some(false)` and `None` apply no
    /// filtering.
    ///
    /// This is the exact candidate set a resolution solver iterates: markets that
    /// have expired but not yet settled and can actually be resolved. It is the
    /// mirror image of [`Self::tradeable_now`] on the expiry axis (expired rather
    /// than live) and lets the caller fetch only the due subset instead of paging
    /// the whole registry and discarding most of it. Settlement state itself is
    /// owned by the clearing canister, so a caller still subtracts the
    /// already-settled ids (see `clearing.list_settled_series`) from this set.
    ///
    /// Like the other clock-dependent filters, the expiry cutoff uses the
    /// canister's own server-side `time()`.
    pub due: Option<bool>,
    /// Optional pagination parameters.
    pub pagination: Option<PaginationParams>,
}

impl ListSeriesParams {
    /// Returns true if the provided series matches all defined filter criteria.
    #[must_use]
    pub fn matches(&self, series: &Series) -> bool {
        if let Some(underlying) = &self.underlying {
            if series.underlying.to_lowercase() != underlying.to_lowercase() {
                return false;
            }
        }

        if let Some(domain) = self.balance_domain {
            if series.balance_domain != domain {
                return false;
            }
        }

        if let Some(payoff_type) = &self.payoff_type {
            if &series.payoff_type != payoff_type {
                return false;
            }
        }

        if let Some(strike) = &self.strike {
            if series.strike.as_ref() != Some(strike) {
                return false;
            }
        }

        if let Some(payout_unit) = &self.payout_unit {
            if &series.payout_unit != payout_unit {
                return false;
            }
        }

        if let Some(oracle_source) = &self.oracle_source {
            if !series
                .oracle_source
                .to_lowercase()
                .contains(&oracle_source.to_lowercase())
            {
                return false;
            }
        }

        if let Some(creator) = self.creator {
            if series.creator != creator {
                return false;
            }
        }

        if let Some(search_term) = &self.search_term {
            let search_term = search_term.to_lowercase();
            let matches_title = series.title.to_lowercase().contains(&search_term);
            let matches_description = series
                .description
                .plain
                .to_lowercase()
                .contains(&search_term);
            let matches_id = series
                .series_id
                .as_str()
                .to_lowercase()
                .contains(&search_term);

            if !matches_title && !matches_description && !matches_id {
                return false;
            }
        }

        true
    }

    /// Returns true if `series` satisfies the `only_unexpired` filter relative to
    /// `now` (nanoseconds since the UNIX epoch).
    ///
    /// Kept separate from [`Self::matches`] (which is a pure function of the
    /// filter and the series) because the expiry cutoff depends on the caller's
    /// notion of "now". The registry passes its own `time()` so the cutoff is
    /// server-authoritative.
    ///
    /// A series is unexpired when its `expiry_ns` is strictly in the future.
    /// When the filter is unset or `Some(false)`, every series passes.
    #[must_use]
    pub fn matches_expiry(&self, series: &Series, now: u64) -> bool {
        if self.only_unexpired == Some(true) {
            series.expiry_ns > now
        } else {
            true
        }
    }

    /// Returns true if `series` satisfies the `tradeable_now` filter relative to
    /// `now` (nanoseconds since the UNIX epoch).
    ///
    /// Separate from [`Self::matches_expiry`] for the same reason that one is
    /// separate from [`Self::matches`]: the cutoff depends on the caller's notion
    /// of "now", and the registry supplies its own `time()` so it stays
    /// server-authoritative.
    ///
    /// When the filter is unset or `Some(false)`, every series passes.
    #[must_use]
    pub fn matches_tradeable_now(&self, series: &Series, now: u64) -> bool {
        if self.tradeable_now == Some(true) {
            series.is_tradeable_at(now)
        } else {
            true
        }
    }

    /// Returns true if `series` satisfies the `due` filter relative to `now`
    /// (nanoseconds since the UNIX epoch).
    ///
    /// A series is due when it is at or past `expiry_ns` (the same
    /// [`SeriesStatus::Expired`] boundary the rest of the system uses; expiry is
    /// inclusive), carries a non-empty resolution clause, and has a resolvable
    /// payoff (see [`Series::has_resolvable_payoff`]). Kept separate from
    /// [`Self::matches`] because the expiry half depends on the caller's notion of
    /// "now"; the registry supplies its own `time()` so the cutoff stays
    /// server-authoritative.
    ///
    /// When the filter is unset or `Some(false)`, every series passes.
    #[must_use]
    pub fn matches_due(&self, series: &Series, now: u64) -> bool {
        if self.due == Some(true) {
            now >= series.expiry_ns
                && !series.resolution.clause.trim().is_empty()
                && series.has_resolvable_payoff()
        } else {
            true
        }
    }

    /// Applies every clock-dependent filter at once.
    ///
    /// Convenience for call sites that must not forget one of them: adding a
    /// further time-based filter later extends this and every caller picks it up.
    #[must_use]
    pub fn matches_time(&self, series: &Series, now: u64) -> bool {
        self.matches_expiry(series, now)
            && self.matches_tradeable_now(series, now)
            && self.matches_due(series, now)
    }
}

/// A paginated page of registered series.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug)]
pub struct SeriesPage {
    /// The list of series in this page.
    pub items: Vec<Series>,
    /// The cursor to be used for the next request, if any.
    pub next_cursor: Option<SeriesId>,
}
