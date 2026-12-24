use candid::{decode_one, encode_one, CandidType, Principal};

use crate::types::{
    series::{is_valid_locale, ListSeriesParams, Outcome, PaginationParams, SeriesStatus},
    BalanceDomain, Description, EngineId, PayoffType, PayoutUnit, Price, Resolution, Series,
    SeriesId, SeriesIdParams, TradingAccess,
};

/// Builds a minimal [`Series`] carrying the given id. Only the id matters
/// for pagination tests.
fn series_with_id(id: &str) -> Series {
    Series {
        series_id: SeriesId::from(id.to_owned()),
        underlying: "ICP".to_owned(),
        expiry_ns: 1_000,
        start_ns: None,
        payoff_type: PayoffType::Binary,
        strike: None,
        settlement_cap: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: None,
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 0,
        title: "t".to_owned(),
        description: Description::plain("d"),
        resolution: Resolution::new("r"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![TradingAccess::Open],
        engine_id: None,
        forked_from: None,
        trading_rules: None,
        locale: None,
    }
}

/// Walking every page with a fixed `limit` must reproduce the full ordered
/// set exactly: no item dropped at a page boundary, none repeated. This is
/// a regression test for an off-by-one where `next_cursor` pointed at the
/// first *un-returned* item while the resume path treats the cursor as
/// exclusive, silently skipping that item.
#[test]
fn pagination_covers_every_item_without_drops_or_dupes() {
    use std::collections::BTreeMap;

    let mut store: BTreeMap<SeriesId, Series> = BTreeMap::new();
    for n in 0..10 {
        // Zero-padded so lexical order matches numeric order.
        let id = format!("s{n:02}");
        store.insert(SeriesId::from(id.clone()), series_with_id(&id));
    }
    let full: Vec<SeriesId> = store.keys().cloned().collect();

    // Try several page sizes, including ones that don't evenly divide the
    // set and one larger than the set.
    for limit in [1_u64, 2, 3, 4, 7, 10, 25] {
        let mut collected: Vec<SeriesId> = Vec::new();
        let mut cursor: Option<SeriesId> = None;

        // Hard bound on iterations to fail fast rather than hang if the
        // cursor ever fails to advance.
        for _ in 0..(full.len() + 5) {
            let params = PaginationParams {
                limit: Some(limit),
                cursor: cursor.clone(),
            };
            // No range pre-exclusion here, so this exercises `apply`'s own
            // `skip_while` fallback against the cursor.
            let (items, next) = PaginationParams::apply(Some(&params), store.iter());
            collected.extend(items.into_iter().map(|s| s.series_id));
            match next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }

        assert_eq!(
            collected, full,
            "limit={limit}: paged traversal must equal the full ordered set"
        );
    }
}

/// Mirrors how the registry actually resumes: it pre-ranges the store with
/// `Bound::Excluded(cursor)` before handing the iterator to `apply`. The
/// returned cursor must be exclusive-resume-safe through that path too:
/// every item returned exactly once, in order.
#[test]
fn pagination_through_excluded_range_resume_has_no_drops() {
    use core::ops::Bound;
    use std::collections::BTreeMap;

    let mut store: BTreeMap<SeriesId, Series> = BTreeMap::new();
    for n in 0..6 {
        let id = format!("s{n}");
        store.insert(SeriesId::from(id.clone()), series_with_id(&id));
    }
    let full: Vec<SeriesId> = store.keys().cloned().collect();

    let mut collected: Vec<SeriesId> = Vec::new();
    let mut cursor: Option<SeriesId> = None;
    for _ in 0..(full.len() + 5) {
        let params = PaginationParams {
            limit: Some(2),
            cursor: cursor.clone(),
        };
        let (items, next) = match cursor.as_ref() {
            Some(c) => PaginationParams::apply(
                Some(&params),
                store.range((Bound::Excluded(c.clone()), Bound::Unbounded)),
            ),
            None => PaginationParams::apply(Some(&params), store.range(..)),
        };
        collected.extend(items.into_iter().map(|s| s.series_id));
        match next {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }

    assert_eq!(collected, full);
}

/// A final page exactly filled to `limit` must not advertise a further
/// cursor (otherwise the caller makes a spurious empty request, or worse,
/// a buggy resume repeats/loses items).
#[test]
fn pagination_full_final_page_has_no_next_cursor() {
    use std::collections::BTreeMap;

    let mut store: BTreeMap<SeriesId, Series> = BTreeMap::new();
    for id in ["s0", "s1", "s2", "s3"] {
        store.insert(SeriesId::from(id.to_owned()), series_with_id(id));
    }

    // First page of 2 → cursor at the last returned id (s1), more remain.
    let (page1, cur1) = PaginationParams::apply(
        Some(&PaginationParams {
            limit: Some(2),
            cursor: None,
        }),
        store.iter(),
    );
    assert_eq!(
        page1
            .iter()
            .map(|s| s.series_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s0", "s1"]
    );
    assert_eq!(cur1.as_ref().map(SeriesId::as_str), Some("s1"));

    // Second page of 2 exactly empties the set → no further cursor.
    let (page2, cur2) = PaginationParams::apply(
        Some(&PaginationParams {
            limit: Some(2),
            cursor: cur1,
        }),
        store.iter(),
    );
    assert_eq!(
        page2
            .iter()
            .map(|s| s.series_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s2", "s3"]
    );
    assert!(cur2.is_none(), "exactly-filled final page must not page on");
}

/// A `limit` of 0 must still make forward progress (it is clamped to 1)
/// rather than returning an empty page with no cursor, which would strand
/// a paging caller. Walking with `limit = 0` therefore drains the whole
/// ordered set, one item per page.
#[test]
fn pagination_limit_zero_is_clamped_and_makes_progress() {
    use std::collections::BTreeMap;

    let mut store: BTreeMap<SeriesId, Series> = BTreeMap::new();
    for id in ["s0", "s1", "s2"] {
        store.insert(SeriesId::from(id.to_owned()), series_with_id(id));
    }
    let full: Vec<SeriesId> = store.keys().cloned().collect();

    let mut collected: Vec<SeriesId> = Vec::new();
    let mut cursor: Option<SeriesId> = None;
    for _ in 0..(full.len() + 5) {
        let params = PaginationParams {
            limit: Some(0),
            cursor: cursor.clone(),
        };
        let (items, next) = PaginationParams::apply(Some(&params), store.iter());
        assert_eq!(items.len(), 1, "limit 0 is clamped to a single-item page");
        collected.extend(items.into_iter().map(|s| s.series_id));
        match next {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }

    assert_eq!(collected, full);
}

#[test]
fn generate_series_id_consistency() {
    let underlying = "ICP";
    let expiry = 1_735_689_600;
    let payoff_type = PayoffType::Call;
    let strike = Some(Price::new(100, 8));
    let precision = 8;
    let payout_unit = PayoutUnit::usd();
    let oracle_source = "coingecko";

    let id1 = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: None,
        fork_caller: None,
        fork_index: None,
    });

    let id2 = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: None,
        fork_caller: None,
        fork_index: None,
    });

    assert_eq!(id1, id2);
}

#[test]
fn generate_series_id_different_expiry() {
    let underlying = "ICP";
    let payoff_type = PayoffType::Call;
    let strike = Some(Price::new(100, 8));
    let precision = 8;
    let payout_unit = PayoutUnit::usd();
    let oracle_source = "coingecko";

    let id1 = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: 100,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: None,
        fork_caller: None,
        fork_index: None,
    });

    let id2 = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: 200,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: None,
        fork_caller: None,
        fork_index: None,
    });

    assert_ne!(id1, id2);
}

#[test]
fn generate_series_id_different_precision() {
    let underlying = "ICP";
    let expiry = 100;
    let payoff_type = PayoffType::Call;
    let strike = Some(Price::new(100, 8));
    let payout_unit = PayoutUnit::usd();
    let oracle_source = "coingecko";

    let id1 = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: 8,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: None,
        fork_caller: None,
        fork_index: None,
    });

    let id2 = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: 10,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: None,
        fork_caller: None,
        fork_index: None,
    });

    assert_ne!(id1, id2);
}

#[test]
fn forked_series_has_different_id() {
    let underlying = "ICP";
    let expiry = 1_735_689_600;
    let payoff_type = PayoffType::Call;
    let strike = Some(Price::new(100, 8));
    let precision = 8;
    let payout_unit = PayoutUnit::usd();
    let oracle_source = "coingecko";
    let caller = Principal::from_slice(&[1]);

    let original = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: None,
        fork_caller: None,
        fork_index: None,
    });

    let forked = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: Some(&original),
        fork_caller: Some(&caller),
        fork_index: Some(0),
    });

    assert_ne!(original, forked);
}

#[test]
fn multiple_forks_produce_distinct_ids() {
    let underlying = "ICP";
    let expiry = 1_735_689_600;
    let payoff_type = PayoffType::Call;
    let strike = Some(Price::new(100, 8));
    let precision = 8;
    let payout_unit = PayoutUnit::usd();
    let oracle_source = "coingecko";
    let caller = Principal::from_slice(&[1]);

    let original = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: None,
        fork_caller: None,
        fork_index: None,
    });

    let fork_0 = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: Some(&original),
        fork_caller: Some(&caller),
        fork_index: Some(0),
    });

    let fork_1 = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: Some(&original),
        fork_caller: Some(&caller),
        fork_index: Some(1),
    });

    assert_ne!(
        fork_0, fork_1,
        "Different fork indices must produce different IDs"
    );
}

#[test]
fn different_callers_produce_distinct_fork_ids() {
    let underlying = "ICP";
    let expiry = 1_735_689_600;
    let payoff_type = PayoffType::Call;
    let strike = Some(Price::new(100, 8));
    let precision = 8;
    let payout_unit = PayoutUnit::usd();
    let oracle_source = "coingecko";
    let alice = Principal::from_slice(&[1]);
    let bob = Principal::from_slice(&[2]);

    let original = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: None,
        fork_caller: None,
        fork_index: None,
    });

    let fork_alice = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: Some(&original),
        fork_caller: Some(&alice),
        fork_index: Some(0),
    });

    let fork_bob = Series::generate_id(&SeriesIdParams {
        underlying,
        expiry_ns: expiry,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: precision,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source,
        balance_domain: BalanceDomain::Settlement,
        forked_from: Some(&original),
        fork_caller: Some(&bob),
        fork_index: Some(0),
    });

    assert_ne!(
        fork_alice, fork_bob,
        "Different callers must produce different fork IDs"
    );
}

#[test]
fn is_valid_locale_accepts_common_tags() {
    for tag in [
        "en",
        "es",
        "it",
        "fr",
        "de",
        "en-US",
        "en-GB",
        "pt-BR",
        "zh-Hant",
        "zh-Hant-HK",
        "sr-Latn-RS",
    ] {
        assert!(is_valid_locale(tag), "expected `{tag}` to be valid");
    }
}

#[test]
fn is_valid_locale_rejects_malformed_tags() {
    for tag in [
        "",
        "e",                    // primary too short
        "english",              // primary too long (>3)
        "en_US",                // wrong separator
        "en-",                  // trailing separator
        "en--US",               // empty subtag
        "en-U",                 // subtag too short
        "en-VERYLONGREGION",    // subtag too long (>8)
        "en US",                // space disallowed
        "en-US-",               // trailing separator
        "12",                   // primary not letters
        "en-abcdefgh-abcdefgh", // exceeds MAX_LOCALE_LEN
    ] {
        assert!(!is_valid_locale(tag), "expected `{tag}` to be rejected");
    }
}

// --- start_ns / trading window ---------------------------------------

fn windowed_series(start_ns: Option<u64>, expiry_ns: u64) -> Series {
    let mut s = series_with_id("s");
    s.start_ns = start_ns;
    s.expiry_ns = expiry_ns;
    s
}

/// Pins the id of an unscheduled series to a literal.
///
/// `start_ns: None` must hash byte-identically to how it did before the field
/// existed, otherwise every already-registered series would change id on
/// upgrade. This golden value predates `start_ns`: if a change to
/// `generate_id` breaks it, that change is not backward compatible.
#[test]
fn unscheduled_series_id_is_unchanged_by_start_ns() {
    let payoff_type = PayoffType::Call;
    let strike = Some(Price::new(100, 8));
    let payout_unit = PayoutUnit::usd();

    let id = Series::generate_id(&SeriesIdParams {
        underlying: "ICP",
        expiry_ns: 1_735_689_600,
        start_ns: None,
        payoff_type: &payoff_type,
        strike: strike.as_ref(),
        settlement_cap: None,
        price_precision: 8,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source: "coingecko",
        balance_domain: BalanceDomain::Settlement,
        forked_from: None,
        fork_caller: None,
        fork_index: None,
    });

    assert_eq!(
        id.as_str(),
        "908081d593ebc096c1392345c40997ac22d0f5f958854bd37c9c9eaeb198d7ec"
    );
}

#[test]
fn start_ns_changes_the_series_id() {
    let payoff_type = PayoffType::Binary;
    let payout_unit = PayoutUnit::usd();
    let params = |start_ns| SeriesIdParams {
        underlying: "ICP",
        expiry_ns: 5_000,
        start_ns,
        payoff_type: &payoff_type,
        strike: None,
        settlement_cap: None,
        price_precision: 8,
        payout_unit: &payout_unit,
        outcomes: None,
        oracle_source: "coingecko",
        balance_domain: BalanceDomain::Settlement,
        forked_from: None,
        fork_caller: None,
        fork_index: None,
    };

    let unscheduled = Series::generate_id(&params(None));
    let early = Series::generate_id(&params(Some(1_000)));
    let late = Series::generate_id(&params(Some(2_000)));

    assert_ne!(unscheduled, early, "None must not collide with a start");
    assert_ne!(early, late, "different starts must be different contracts");
}

#[test]
fn status_is_live_when_no_start_is_set() {
    let series = windowed_series(None, 1_000);

    assert_eq!(series.status(0), SeriesStatus::Live);
    assert_eq!(series.status(999), SeriesStatus::Live);
}

/// The window is inclusive at the open and exclusive at the close: a series
/// is live at exactly `start_ns` and expired at exactly `expiry_ns`.
#[test]
fn status_boundaries_are_inclusive_open_exclusive_close() {
    let series = windowed_series(Some(100), 200);

    assert_eq!(series.status(99), SeriesStatus::Upcoming);
    assert_eq!(series.status(100), SeriesStatus::Live, "live at the open");
    assert_eq!(series.status(199), SeriesStatus::Live);
    assert_eq!(
        series.status(200),
        SeriesStatus::Expired,
        "expired at the close"
    );
    assert_eq!(series.status(201), SeriesStatus::Expired);
}

#[test]
fn tradeable_now_filter_excludes_upcoming_series() {
    let upcoming = windowed_series(Some(100), 200);
    let live = windowed_series(None, 200);

    let params = ListSeriesParams {
        tradeable_now: Some(true),
        ..Default::default()
    };

    assert!(!params.matches_tradeable_now(&upcoming, 50));
    assert!(params.matches_tradeable_now(&upcoming, 100));
    assert!(params.matches_tradeable_now(&live, 50));
}

/// `only_unexpired` deliberately keeps its old, wider meaning: a scheduled
/// series that has not opened yet is still unexpired.
#[test]
fn only_unexpired_still_admits_upcoming_series() {
    let upcoming = windowed_series(Some(100), 200);

    let params = ListSeriesParams {
        only_unexpired: Some(true),
        ..Default::default()
    };

    assert!(params.matches_expiry(&upcoming, 50));
    assert!(
        params.matches_time(&upcoming, 50),
        "no tradeable_now filter set"
    );
}

#[test]
fn matches_time_applies_both_filters() {
    let upcoming = windowed_series(Some(100), 200);

    let params = ListSeriesParams {
        only_unexpired: Some(true),
        tradeable_now: Some(true),
        ..Default::default()
    };

    assert!(!params.matches_time(&upcoming, 50), "not open yet");
    assert!(params.matches_time(&upcoming, 150), "inside the window");
    assert!(!params.matches_time(&upcoming, 250), "expired");
}

// --- due filter -------------------------------------------------------

/// `has_resolvable_payoff` must dereference exactly the fields the clearing
/// canister's payoff formula needs: nothing extra for `Binary`, a `strike`
/// for `Call`/`Put`, and at least one outcome for `Categorical`.
#[test]
fn has_resolvable_payoff_matches_required_data() {
    let mut binary = series_with_id("s");
    binary.payoff_type = PayoffType::Binary;
    binary.strike = None;
    assert!(binary.has_resolvable_payoff(), "binary needs no strike");

    let mut call_no_strike = series_with_id("s");
    call_no_strike.payoff_type = PayoffType::Call;
    call_no_strike.strike = None;
    assert!(
        !call_no_strike.has_resolvable_payoff(),
        "a call with no strike cannot settle"
    );

    let mut put_with_strike = series_with_id("s");
    put_with_strike.payoff_type = PayoffType::Put;
    put_with_strike.strike = Some(Price::new(100, 8));
    assert!(put_with_strike.has_resolvable_payoff());

    let mut categorical_empty = series_with_id("s");
    categorical_empty.payoff_type = PayoffType::Categorical;
    categorical_empty.outcomes = Some(vec![]);
    assert!(
        !categorical_empty.has_resolvable_payoff(),
        "a categorical with no outcomes cannot settle"
    );

    let mut categorical = series_with_id("s");
    categorical.payoff_type = PayoffType::Categorical;
    categorical.outcomes = Some(vec![Outcome {
        id: "yes".to_owned().into(),
        title: "Yes".to_owned(),
        description: None,
        icon_url: None,
    }]);
    assert!(categorical.has_resolvable_payoff());
}

/// A due series is expired (expiry is inclusive), resolvable, and carries a
/// resolution clause.
#[test]
fn due_filter_selects_expired_resolvable_series() {
    let series = windowed_series(None, 200); // Binary, clause "r", no strike needed

    let params = ListSeriesParams {
        due: Some(true),
        ..Default::default()
    };

    assert!(!params.matches_due(&series, 199), "still live, not due");
    assert!(
        params.matches_due(&series, 200),
        "due at exactly expiry (inclusive)"
    );
    assert!(params.matches_due(&series, 250), "still due after expiry");
}

/// An expired market whose payoff cannot be settled (a call with no strike)
/// is not due work: the solver would only hit a payoff error on it.
#[test]
fn due_filter_excludes_unresolvable_expired_series() {
    let mut series = windowed_series(None, 200);
    series.payoff_type = PayoffType::Call;
    series.strike = None;

    let params = ListSeriesParams {
        due: Some(true),
        ..Default::default()
    };

    assert!(
        !params.matches_due(&series, 250),
        "expired but unresolvable must be excluded"
    );
}

/// An expired market with a blank resolution clause is not due: there is no
/// stated rule to resolve it by. (`add_series` rejects empty clauses, so this
/// guards a defensive edge rather than a common state.)
#[test]
fn due_filter_excludes_blank_resolution_clause() {
    let mut series = windowed_series(None, 200);
    series.resolution = Resolution::new("   ");

    let params = ListSeriesParams {
        due: Some(true),
        ..Default::default()
    };

    assert!(!params.matches_due(&series, 250));
}

/// `due` unset or `Some(false)` filters nothing.
#[test]
fn due_filter_unset_admits_everything() {
    let live = windowed_series(None, 200);

    let unset = ListSeriesParams::default();
    assert!(unset.matches_due(&live, 50), "None applies no filter");

    let disabled = ListSeriesParams {
        due: Some(false),
        ..Default::default()
    };
    assert!(
        disabled.matches_due(&live, 50),
        "Some(false) applies no filter"
    );
}

/// Stable state written before `start_ns` existed must still decode, with the
/// field defaulting to `None`. Candid treats an absent `opt` record field as
/// null, which is why this needs no migration, but the guarantee is load
/// bearing enough to pin with a test.
#[test]
fn legacy_blob_without_start_ns_decodes_as_none() {
    /// The current [`Series`] shape minus `start_ns`, mirroring what older
    /// canister versions wrote to stable memory.
    #[derive(CandidType)]
    struct PreStartNsSeries {
        series_id: SeriesId,
        underlying: String,
        expiry_ns: u64,
        payoff_type: PayoffType,
        strike: Option<Price>,
        price_precision: u8,
        payout_unit: PayoutUnit,
        outcomes: Option<Vec<Outcome>>,
        oracle_source: String,
        creator: Principal,
        created_at_ns: u64,
        title: String,
        description: Description,
        resolution: Resolution,
        icon_url: Option<String>,
        banner_url: Option<String>,
        balance_domain: BalanceDomain,
        trading_access: Vec<TradingAccess>,
        engine_id: Option<EngineId>,
        forked_from: Option<SeriesId>,
        locale: Option<String>,
    }

    let legacy = PreStartNsSeries {
        series_id: SeriesId::from("s".to_owned()),
        underlying: "ICP".to_owned(),
        expiry_ns: 1_000,
        payoff_type: PayoffType::Binary,
        strike: None,
        price_precision: 8,
        payout_unit: PayoutUnit::usd(),
        outcomes: None,
        oracle_source: "oracle".to_owned(),
        creator: Principal::anonymous(),
        created_at_ns: 0,
        title: "t".to_owned(),
        description: Description::plain("d"),
        resolution: Resolution::new("r"),
        icon_url: None,
        banner_url: None,
        balance_domain: BalanceDomain::Settlement,
        trading_access: vec![TradingAccess::Open],
        engine_id: None,
        forked_from: None,
        locale: None,
    };

    let bytes = encode_one(&legacy).expect("encode legacy series");
    let decoded: Series = decode_one(&bytes).expect("decode into current Series");

    assert_eq!(decoded.start_ns, None);
    assert_eq!(decoded.expiry_ns, 1_000);
}
