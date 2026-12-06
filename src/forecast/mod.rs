//! Monthly cost forecasting engine, top movers breakdown, and budget tracker.
//!
//! All day boundaries (`YYYY-MM-DD`) and intraday elapsed/remaining fractions are
//! computed in **UTC** consistently with SQLite `llm_usage_logs.timestamp`
//! (RFC3339 UTC strings stored via `Utc::now().to_rfc3339()`).
//!
//! To prevent intraday downward bias (e.g. a partial day at 01:00 UTC dragging
//! 7-day / MTD averages down), daily run-rate metrics (`mtd_daily_avg_usd`,
//! `last_7d_daily_avg_usd`, `stddev_14d_usd`) are computed strictly across **completed**
//! UTC calendar days ending yesterday UTC, while projection adds
//! `blended_daily_rate * (full_remaining_days + today_remaining_fraction)` onto
//! actual MTD spend (which already includes partial spend from today).

use crate::config::{BudgetConfig, BudgetScopeKind};
use crate::storage::{DailyCostRow, DimensionDailyCostRow, ForecastDimension, Storage};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Timelike, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetState {
    Ok,
    Warn,
    Over,
    Exceeded,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetStatus {
    pub scope: String,
    pub id: String,
    pub label: String,
    pub monthly_usd: f64,
    pub warn_pct: f64,
    pub mtd_usd: f64,
    pub projected_usd: f64,
    pub mtd_pct: f64,
    pub projected_pct: f64,
    pub state: BudgetState,
    pub estimated_cross_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForecastDailyPoint {
    pub day: String,
    pub day_of_month: u32,
    pub actual_daily_usd: Option<f64>,
    pub actual_cumulative_usd: Option<f64>,
    pub projected_daily_usd: Option<f64>,
    pub projected_cumulative_usd: Option<f64>,
    pub band_low_usd: Option<f64>,
    pub band_high_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForecastBreakdownRow {
    pub id: String,
    pub label: String,
    pub mtd_usd: f64,
    pub projected_usd: f64,
    pub saved_cost_usd: f64,
    pub requests: u64,
    pub last_7d_usd: f64,
    pub prev_7d_usd: f64,
    pub change_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForecastBreakdowns {
    pub gateways: Vec<ForecastBreakdownRow>,
    pub combos: Vec<ForecastBreakdownRow>,
    pub providers: Vec<ForecastBreakdownRow>,
    pub virtual_keys: Vec<ForecastBreakdownRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForecastTotals {
    pub mtd_usd: f64,
    pub projected_usd: f64,
    pub band_low_usd: f64,
    pub band_high_usd: f64,
    pub blended_daily_rate_usd: f64,
    pub mtd_daily_avg_usd: f64,
    pub last_7d_daily_avg_usd: f64,
    pub prev_month_last_7d_daily_avg_usd: f64,
    pub stddev_14d_usd: f64,
    pub saved_cost_mtd_usd: f64,
    pub requests_mtd: u64,
    /// Number of completed UTC calendar days in the target month.
    pub elapsed_days: u32,
    /// Number of full remaining UTC calendar days after today.
    pub remaining_days: u32,
    /// Fraction of today remaining in UTC (`(86400 - secs_since_midnight) / 86400`), `0.0` for non-current months.
    pub today_remaining_fraction: f64,
    pub days_in_month: u32,
    pub low_confidence: bool,
    pub used_prev_month_fallback: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForecastBudgets {
    pub global: Option<BudgetStatus>,
    pub scopes: Vec<BudgetStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForecastResponse {
    pub month: String,
    pub timezone: &'static str,
    pub as_of_day: String,
    pub totals: ForecastTotals,
    pub series: Vec<ForecastDailyPoint>,
    pub breakdowns: ForecastBreakdowns,
    pub budgets: ForecastBudgets,
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    NaiveDate::from_ymd_opt(ny, nm, 1)
        .expect("valid next month")
        .pred_opt()
        .expect("valid month end")
        .day()
}

pub fn parse_month_param(
    month_param: Option<&str>,
    today: NaiveDate,
) -> Result<(i32, u32), String> {
    let Some(raw) = month_param.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((today.year(), today.month()));
    };
    let Some((y_str, m_str)) = raw.split_once('-') else {
        return Err(format!("Invalid month '{}', expected YYYY-MM", raw));
    };
    if y_str.len() != 4 || m_str.len() != 2 {
        return Err(format!("Invalid month '{}', expected YYYY-MM", raw));
    }
    let y: i32 = y_str
        .parse()
        .map_err(|_| format!("Invalid year in month '{}'", raw))?;
    let m: u32 = m_str
        .parse()
        .map_err(|_| format!("Invalid month number in '{}'", raw))?;
    if !(1..=12).contains(&m) || !(1970..=2100).contains(&y) {
        return Err(format!("Month '{}' out of supported range", raw));
    }
    Ok((y, m))
}

fn day_key(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

fn round_usd(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

fn round_pct(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn query_bounds_for_month(year: i32, month: u32, today: NaiveDate) -> (NaiveDate, NaiveDate) {
    let first = NaiveDate::from_ymd_opt(year, month, 1).unwrap();
    let total_days = days_in_month(year, month);
    let last = NaiveDate::from_ymd_opt(year, month, total_days).unwrap();
    let prev_month_end = first.pred_opt().unwrap();
    let prev_7d_start = prev_month_end - Duration::days(6);

    let last_completed_day = if (year, month) < (today.year(), today.month()) {
        last
    } else if (year, month) == (today.year(), today.month()) {
        today.pred_opt().unwrap_or(prev_month_end)
    } else {
        prev_month_end
    };
    let trailing_14d_start = last_completed_day - Duration::days(13);
    let earliest = first.min(prev_7d_start).min(trailing_14d_start);
    (earliest, last.max(today))
}

pub fn compute_forecast(
    storage: &Storage,
    budget: &BudgetConfig,
    month_param: Option<&str>,
) -> Result<ForecastResponse, String> {
    let now = Utc::now();
    let today = now.date_naive();
    let (year, month) = parse_month_param(month_param, today)?;
    let (from_date, to_date) = query_bounds_for_month(year, month, today);
    let from_str = day_key(from_date);
    let to_str = day_key(to_date);

    let daily_rows = storage
        .daily_cost_totals(&from_str, &to_str)
        .map_err(|e| format!("Failed aggregating daily costs: {}", e))?;
    let gw_rows = storage
        .daily_cost_by_dimension(ForecastDimension::Gateway, &from_str, &to_str)
        .map_err(|e| format!("Failed aggregating gateway costs: {}", e))?;
    let combo_rows = storage
        .daily_cost_by_dimension(ForecastDimension::Combo, &from_str, &to_str)
        .map_err(|e| format!("Failed aggregating combo costs: {}", e))?;
    let provider_rows = storage
        .daily_cost_by_dimension(ForecastDimension::Provider, &from_str, &to_str)
        .map_err(|e| format!("Failed aggregating provider costs: {}", e))?;
    let vk_rows = storage
        .daily_cost_by_dimension(ForecastDimension::VirtualKey, &from_str, &to_str)
        .map_err(|e| format!("Failed aggregating virtual key costs: {}", e))?;

    Ok(compute_forecast_at(
        year,
        month,
        now,
        &daily_rows,
        DimensionInputs {
            gateways: &gw_rows,
            combos: &combo_rows,
            providers: &provider_rows,
            virtual_keys: &vk_rows,
        },
        budget,
    ))
}

pub struct DimensionInputs<'a> {
    pub gateways: &'a [DimensionDailyCostRow],
    pub combos: &'a [DimensionDailyCostRow],
    pub providers: &'a [DimensionDailyCostRow],
    pub virtual_keys: &'a [DimensionDailyCostRow],
}

#[derive(Clone, Copy)]
struct MonthHorizon {
    month_start: NaiveDate,
    prev_month_end: NaiveDate,
    total_days: u32,
    /// Last day included in MTD actuals (`total_days` for past, `today.day()` for current, `0` for future).
    actual_through_day: u32,
    /// Number of completed UTC days in this month (`today.day() - 1` for current month).
    completed_days: u32,
    /// Full remaining calendar days after today (`0` for past or final day of current month).
    full_remaining_days: u32,
    /// Remaining fraction of today UTC in `[0.0, 1.0]` (`0.0` for past/future months).
    today_remaining_frac: f64,
    /// Effective remaining days (`full_remaining_days as f64 + today_remaining_frac`).
    effective_remaining_days: f64,
    /// Last completed UTC calendar day (`yesterday` UTC for current month).
    last_completed_day: NaiveDate,
    as_of_day: NaiveDate,
}

impl MonthHorizon {
    fn for_month(year: i32, month: u32, now: DateTime<Utc>) -> Self {
        let today = now.date_naive();
        let total_days = days_in_month(year, month);
        let month_start = NaiveDate::from_ymd_opt(year, month, 1).unwrap();
        let month_end = NaiveDate::from_ymd_opt(year, month, total_days).unwrap();
        let prev_month_end = month_start.pred_opt().unwrap();

        if (year, month) < (today.year(), today.month()) {
            Self {
                month_start,
                prev_month_end,
                total_days,
                actual_through_day: total_days,
                completed_days: total_days,
                full_remaining_days: 0,
                today_remaining_frac: 0.0,
                effective_remaining_days: 0.0,
                last_completed_day: month_end,
                as_of_day: month_end,
            }
        } else if (year, month) == (today.year(), today.month()) {
            let today_dom = today.day().min(total_days);
            let completed_days = today_dom.saturating_sub(1);
            let full_remaining_days = total_days.saturating_sub(today_dom);
            let secs_elapsed = now.num_seconds_from_midnight() as f64;
            let today_remaining_frac = ((86_400.0 - secs_elapsed) / 86_400.0).clamp(0.0, 1.0);
            Self {
                month_start,
                prev_month_end,
                total_days,
                actual_through_day: today_dom,
                completed_days,
                full_remaining_days,
                today_remaining_frac,
                effective_remaining_days: full_remaining_days as f64 + today_remaining_frac,
                last_completed_day: today.pred_opt().unwrap_or(prev_month_end),
                as_of_day: today,
            }
        } else {
            Self {
                month_start,
                prev_month_end,
                total_days,
                actual_through_day: 0,
                completed_days: 0,
                full_remaining_days: total_days,
                today_remaining_frac: 0.0,
                effective_remaining_days: total_days as f64,
                last_completed_day: prev_month_end,
                as_of_day: prev_month_end,
            }
        }
    }
}

pub fn compute_forecast_at(
    year: i32,
    month: u32,
    now_utc: DateTime<Utc>,
    daily_rows: &[DailyCostRow],
    dims: DimensionInputs<'_>,
    budget: &BudgetConfig,
) -> ForecastResponse {
    let hz = MonthHorizon::for_month(year, month, now_utc);
    let daily_map: HashMap<&str, &DailyCostRow> =
        daily_rows.iter().map(|r| (r.day.as_str(), r)).collect();
    let cost_on = |d: NaiveDate| -> f64 {
        daily_map
            .get(day_key(d).as_str())
            .map(|r| r.cost_usd)
            .unwrap_or(0.0)
    };

    // 1. Month-to-date totals: distinguish completed days (for averages) from partial today (for MTD actuals).
    let mut mtd_completed_usd = 0.0f64;
    let mut mtd_usd = 0.0f64;
    let mut saved_mtd = 0.0f64;
    let mut requests_mtd = 0u64;
    let mut active_completed_days = 0u32;
    let mut mtd_cum_by_day: Vec<(String, f64)> = Vec::with_capacity(hz.actual_through_day as usize);

    for d in 1..=hz.actual_through_day {
        let dt = NaiveDate::from_ymd_opt(year, month, d).unwrap();
        let ds = day_key(dt);
        if let Some(row) = daily_map.get(ds.as_str()) {
            mtd_usd += row.cost_usd;
            saved_mtd += row.saved_cost_usd;
            requests_mtd += row.requests;
            if d <= hz.completed_days {
                mtd_completed_usd += row.cost_usd;
                if row.cost_usd > 0.0 || row.requests > 0 {
                    active_completed_days += 1;
                }
            }
        }
        mtd_cum_by_day.push((ds, mtd_usd));
    }

    let mtd_avg = if hz.completed_days > 0 {
        mtd_completed_usd / hz.completed_days as f64
    } else {
        0.0
    };

    // 2. Trailing 7-day average & previous-month last 7-day average on COMPLETED UTC days.
    let last_7d_sum: f64 = (0..7)
        .map(|i| cost_on(hz.last_completed_day - Duration::days(i)))
        .sum();
    let last_7d_avg = last_7d_sum / 7.0;

    let prev_7d_sum: f64 = (0..7)
        .map(|i| cost_on(hz.prev_month_end - Duration::days(i)))
        .sum();
    let prev_7d_avg = prev_7d_sum / 7.0;

    // 3. Blended daily rate & start-of-month fallback (< 3 completed days in month).
    let mut used_prev_month_fallback = false;
    let mut low_confidence = false;
    let blended_daily_rate = if hz.effective_remaining_days == 0.0 {
        mtd_avg
    } else if hz.completed_days < 3 {
        low_confidence = true;
        if prev_7d_sum > 0.0 {
            used_prev_month_fallback = true;
            prev_7d_avg
        } else {
            mtd_avg
        }
    } else {
        0.7 * last_7d_avg + 0.3 * mtd_avg
    };

    // 4. Confidence band from stddev of last 14 COMPLETED UTC days.
    let trailing_14: Vec<f64> = (0..14)
        .map(|i| cost_on(hz.last_completed_day - Duration::days(i)))
        .collect();
    let mean_14 = trailing_14.iter().sum::<f64>() / 14.0;
    let variance_14 = trailing_14
        .iter()
        .map(|x| {
            let diff = *x - mean_14;
            diff * diff
        })
        .sum::<f64>()
        / 14.0;
    let stddev_14d = variance_14.sqrt();
    if hz.effective_remaining_days > 0.0
        && (active_completed_days < 3 || (mtd_completed_usd == 0.0 && prev_7d_sum == 0.0))
    {
        low_confidence = true;
    }

    let projected_usd = mtd_usd + hz.effective_remaining_days * blended_daily_rate;
    let half_band_end = stddev_14d * hz.effective_remaining_days.sqrt();
    let band_low_end = (projected_usd - half_band_end).max(mtd_usd);
    let band_high_end = projected_usd + half_band_end;

    // 5. Daily cumulative chart series across all calendar days in the target month.
    let mut series = Vec::with_capacity(hz.total_days as usize);
    let mut running_actual = 0.0f64;
    for d in 1..=hz.total_days {
        let dt = NaiveDate::from_ymd_opt(year, month, d).unwrap();
        let ds = day_key(dt);
        if d <= hz.actual_through_day {
            let day_cost = daily_map
                .get(ds.as_str())
                .map(|r| r.cost_usd)
                .unwrap_or(0.0);
            running_actual += day_cost;
            let is_as_of_day = d == hz.actual_through_day && hz.effective_remaining_days > 0.0;
            let (proj_cum, band_low, band_high) = if is_as_of_day {
                if hz.full_remaining_days == 0 {
                    // Final day of current month, intraday: anchor shows end-of-day projection.
                    (
                        Some(round_usd(projected_usd)),
                        Some(round_usd(band_low_end)),
                        Some(round_usd(band_high_end)),
                    )
                } else {
                    // Connect dashed projection smoothly starting at today's cumulative spend.
                    (
                        Some(round_usd(running_actual)),
                        Some(round_usd(running_actual)),
                        Some(round_usd(running_actual)),
                    )
                }
            } else {
                (None, None, None)
            };
            series.push(ForecastDailyPoint {
                day: ds,
                day_of_month: d,
                actual_daily_usd: Some(round_usd(day_cost)),
                actual_cumulative_usd: Some(round_usd(running_actual)),
                projected_daily_usd: None,
                projected_cumulative_usd: proj_cum,
                band_low_usd: band_low,
                band_high_usd: band_high,
            });
        } else {
            let full_days_after_today = (d - hz.actual_through_day) as f64;
            let rem_until_end_of_d = if hz.actual_through_day > 0 {
                hz.today_remaining_frac + full_days_after_today
            } else {
                full_days_after_today
            };
            let cum_proj = mtd_usd + rem_until_end_of_d * blended_daily_rate;
            let half = stddev_14d * rem_until_end_of_d.sqrt();
            series.push(ForecastDailyPoint {
                day: ds,
                day_of_month: d,
                actual_daily_usd: None,
                actual_cumulative_usd: None,
                projected_daily_usd: Some(round_usd(blended_daily_rate)),
                projected_cumulative_usd: Some(round_usd(cum_proj)),
                band_low_usd: Some(round_usd((cum_proj - half).max(mtd_usd))),
                band_high_usd: Some(round_usd(cum_proj + half)),
            });
        }
    }

    // 6. Dimension breakdowns (MTD, projected, saved cost, completed-day 7d vs prev-7d movers).
    let gw_breakdown = build_dimension_breakdown(dims.gateways, &hz);
    let combo_breakdown = build_dimension_breakdown(dims.combos, &hz);
    let provider_breakdown = build_dimension_breakdown(dims.providers, &hz);
    let vk_breakdown = build_dimension_breakdown(dims.virtual_keys, &hz);

    // 7. Budgets (informational state & estimated crossing date).
    let global_budget = budget.monthly_usd.map(|monthly| {
        evaluate_budget_status(
            "global",
            "global",
            "Global Monthly Budget",
            monthly,
            budget.warn_pct,
            mtd_usd,
            projected_usd,
            blended_daily_rate,
            &hz,
            &mtd_cum_by_day,
        )
    });

    let mut scope_budgets = Vec::with_capacity(budget.scopes.len());
    for sc in &budget.scopes {
        let warn_pct = sc.warn_pct.unwrap_or(budget.warn_pct);
        let rows = match sc.kind {
            BudgetScopeKind::VirtualKey => dims.virtual_keys,
            BudgetScopeKind::Combo => dims.combos,
            BudgetScopeKind::Gateway => dims.gateways,
        };
        let matched: Vec<&DimensionDailyCostRow> = rows
            .iter()
            .filter(|r| {
                r.id == sc.id || (sc.kind == BudgetScopeKind::VirtualKey && r.label == sc.id)
            })
            .collect();
        let (sc_mtd, sc_proj, sc_rate, sc_cum, sc_label) =
            compute_single_scope_metrics(&matched, &sc.id, &hz);
        scope_budgets.push(evaluate_budget_status(
            sc.kind.as_str(),
            &sc.id,
            &sc_label,
            sc.monthly_usd,
            warn_pct,
            sc_mtd,
            sc_proj,
            sc_rate,
            &hz,
            &sc_cum,
        ));
    }

    ForecastResponse {
        month: format!("{:04}-{:02}", year, month),
        timezone: "UTC",
        as_of_day: day_key(hz.as_of_day),
        totals: ForecastTotals {
            mtd_usd: round_usd(mtd_usd),
            projected_usd: round_usd(projected_usd),
            band_low_usd: round_usd(band_low_end),
            band_high_usd: round_usd(band_high_end),
            blended_daily_rate_usd: round_usd(blended_daily_rate),
            mtd_daily_avg_usd: round_usd(mtd_avg),
            last_7d_daily_avg_usd: round_usd(last_7d_avg),
            prev_month_last_7d_daily_avg_usd: round_usd(prev_7d_avg),
            stddev_14d_usd: round_usd(stddev_14d),
            saved_cost_mtd_usd: round_usd(saved_mtd),
            requests_mtd,
            elapsed_days: hz.completed_days,
            remaining_days: hz.full_remaining_days,
            today_remaining_fraction: (hz.today_remaining_frac * 10000.0).round() / 10000.0,
            days_in_month: hz.total_days,
            low_confidence,
            used_prev_month_fallback,
        },
        series,
        breakdowns: ForecastBreakdowns {
            gateways: gw_breakdown,
            combos: combo_breakdown,
            providers: provider_breakdown,
            virtual_keys: vk_breakdown,
        },
        budgets: ForecastBudgets {
            global: global_budget,
            scopes: scope_budgets,
        },
    }
}

fn build_dimension_breakdown(
    rows: &[DimensionDailyCostRow],
    hz: &MonthHorizon,
) -> Vec<ForecastBreakdownRow> {
    struct Acc<'a> {
        id: String,
        label: String,
        by_day: HashMap<&'a str, &'a DimensionDailyCostRow>,
    }

    let mut map: BTreeMap<String, Acc<'_>> = BTreeMap::new();
    for r in rows {
        let entry = map.entry(r.id.clone()).or_insert_with(|| Acc {
            id: r.id.clone(),
            label: r.label.clone(),
            by_day: HashMap::new(),
        });
        if r.label != r.id && entry.label == entry.id {
            entry.label = r.label.clone();
        }
        entry.by_day.insert(r.day.as_str(), r);
    }

    let mut out: Vec<ForecastBreakdownRow> = map
        .into_values()
        .filter_map(|acc| {
            let day_cost = |d: NaiveDate| -> f64 {
                acc.by_day
                    .get(day_key(d).as_str())
                    .map(|r| r.cost_usd)
                    .unwrap_or(0.0)
            };
            let mut mtd_completed = 0.0f64;
            let mut mtd_usd = 0.0f64;
            let mut saved_usd = 0.0f64;
            let mut reqs = 0u64;
            for offset in 0..hz.actual_through_day {
                let dt = hz.month_start + Duration::days(offset as i64);
                if let Some(r) = acc.by_day.get(day_key(dt).as_str()) {
                    mtd_usd += r.cost_usd;
                    saved_usd += r.saved_cost_usd;
                    reqs += r.requests;
                    if offset < hz.completed_days {
                        mtd_completed += r.cost_usd;
                    }
                }
            }
            let last_7d: f64 = (0..7)
                .map(|i| day_cost(hz.last_completed_day - Duration::days(i)))
                .sum();
            let prev_7d: f64 = (7..14)
                .map(|i| day_cost(hz.last_completed_day - Duration::days(i)))
                .sum();
            let prev_month_7d: f64 = (0..7)
                .map(|i| day_cost(hz.prev_month_end - Duration::days(i)))
                .sum();

            if reqs == 0
                && mtd_usd == 0.0
                && last_7d == 0.0
                && prev_7d == 0.0
                && prev_month_7d == 0.0
            {
                return None;
            }

            let mtd_avg = if hz.completed_days > 0 {
                mtd_completed / hz.completed_days as f64
            } else {
                0.0
            };
            let rate = if hz.effective_remaining_days == 0.0 {
                mtd_avg
            } else if hz.completed_days < 3 {
                if prev_month_7d > 0.0 {
                    prev_month_7d / 7.0
                } else {
                    mtd_avg
                }
            } else {
                0.7 * (last_7d / 7.0) + 0.3 * mtd_avg
            };
            let proj = mtd_usd + hz.effective_remaining_days * rate;
            let change_pct = if prev_7d > 0.0 {
                Some(round_pct(((last_7d - prev_7d) / prev_7d) * 100.0))
            } else if last_7d > 0.0 {
                Some(100.0)
            } else {
                None
            };

            Some(ForecastBreakdownRow {
                id: acc.id,
                label: acc.label,
                mtd_usd: round_usd(mtd_usd),
                projected_usd: round_usd(proj),
                saved_cost_usd: round_usd(saved_usd),
                requests: reqs,
                last_7d_usd: round_usd(last_7d),
                prev_7d_usd: round_usd(prev_7d),
                change_pct,
            })
        })
        .collect();

    out.sort_by(|a, b| {
        b.projected_usd
            .total_cmp(&a.projected_usd)
            .then_with(|| b.mtd_usd.total_cmp(&a.mtd_usd))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

fn compute_single_scope_metrics(
    matched: &[&DimensionDailyCostRow],
    fallback_label: &str,
    hz: &MonthHorizon,
) -> (f64, f64, f64, Vec<(String, f64)>, String) {
    let mut by_day: HashMap<&str, f64> = HashMap::new();
    let mut label = fallback_label.to_string();
    for r in matched {
        *by_day.entry(r.day.as_str()).or_insert(0.0) += r.cost_usd;
        if !r.label.is_empty() && r.label != r.id {
            label = r.label.clone();
        }
    }
    let cost_on = |d: NaiveDate| by_day.get(day_key(d).as_str()).copied().unwrap_or(0.0);

    let mut mtd_completed = 0.0f64;
    let mut mtd = 0.0f64;
    let mut cum = Vec::with_capacity(hz.actual_through_day as usize);
    for off in 0..hz.actual_through_day {
        let dt = hz.month_start + Duration::days(off as i64);
        let ds = day_key(dt);
        let c = by_day.get(ds.as_str()).copied().unwrap_or(0.0);
        mtd += c;
        if off < hz.completed_days {
            mtd_completed += c;
        }
        cum.push((ds, mtd));
    }
    let mtd_avg = if hz.completed_days > 0 {
        mtd_completed / hz.completed_days as f64
    } else {
        0.0
    };
    let last_7d: f64 = (0..7)
        .map(|i| cost_on(hz.last_completed_day - Duration::days(i)))
        .sum();
    let prev_month_7d: f64 = (0..7)
        .map(|i| cost_on(hz.prev_month_end - Duration::days(i)))
        .sum();
    let rate = if hz.effective_remaining_days == 0.0 {
        mtd_avg
    } else if hz.completed_days < 3 {
        if prev_month_7d > 0.0 {
            prev_month_7d / 7.0
        } else {
            mtd_avg
        }
    } else {
        0.7 * (last_7d / 7.0) + 0.3 * mtd_avg
    };
    let proj = mtd + hz.effective_remaining_days * rate;
    (mtd, proj, rate, cum, label)
}

fn evaluate_budget_status(
    scope: &str,
    id: &str,
    label: &str,
    monthly_usd: f64,
    warn_pct: f64,
    mtd_usd: f64,
    projected_usd: f64,
    daily_rate: f64,
    hz: &MonthHorizon,
    mtd_cum_by_day: &[(String, f64)],
) -> BudgetStatus {
    let mtd_pct = (mtd_usd / monthly_usd) * 100.0;
    let projected_pct = (projected_usd / monthly_usd) * 100.0;

    let (state, estimated_cross_date) = if mtd_usd >= monthly_usd {
        let crossed = mtd_cum_by_day
            .iter()
            .find(|(_, cum)| *cum >= monthly_usd)
            .map(|(day, _)| day.clone())
            .or_else(|| Some(day_key(hz.as_of_day)));
        (BudgetState::Exceeded, crossed)
    } else if projected_usd >= monthly_usd {
        let cross_day = if daily_rate > 0.0 && hz.effective_remaining_days > 0.0 {
            let needed_total = monthly_usd - mtd_usd;
            let today_cap = hz.today_remaining_frac * daily_rate;
            if needed_total <= today_cap {
                hz.as_of_day
            } else {
                let after_today = ((needed_total - today_cap) / daily_rate)
                    .ceil()
                    .clamp(1.0, hz.full_remaining_days.max(1) as f64)
                    as i64;
                hz.as_of_day + Duration::days(after_today)
            }
        } else {
            hz.as_of_day + Duration::days(hz.full_remaining_days as i64)
        };
        (BudgetState::Over, Some(day_key(cross_day)))
    } else if projected_pct >= warn_pct {
        (BudgetState::Warn, None)
    } else {
        (BudgetState::Ok, None)
    };

    BudgetStatus {
        scope: scope.to_string(),
        id: id.to_string(),
        label: label.to_string(),
        monthly_usd: round_usd(monthly_usd),
        warn_pct,
        mtd_usd: round_usd(mtd_usd),
        projected_usd: round_usd(projected_usd),
        mtd_pct: round_pct(mtd_pct),
        projected_pct: round_pct(projected_pct),
        state,
        estimated_cross_date,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BudgetScopeConfig, BudgetScopeKind};
    use chrono::TimeZone;

    fn utc_at(y: i32, m: u32, d: u32, h: u32, min: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, min, s).unwrap()
    }

    fn d_row(day: &str, cost_usd: f64, requests: u64) -> DailyCostRow {
        DailyCostRow {
            day: day.to_string(),
            cost_usd,
            saved_cost_usd: 0.0,
            requests,
        }
    }

    fn empty_dims() -> DimensionInputs<'static> {
        DimensionInputs {
            gateways: &[],
            combos: &[],
            providers: &[],
            virtual_keys: &[],
        }
    }

    #[test]
    fn intraday_01_utc_does_not_drag_projection_down() {
        // Dec 1..14 are completed days spending $2.00/day ($28.00 completed).
        let mut rows = Vec::new();
        for d in 1..=14 {
            rows.push(d_row(&format!("2026-12-{:02}", d), 2.0, 10));
        }

        // Case A: 01:00 UTC on Dec 15 with $0 spent yet today.
        let now_01 = utc_at(2026, 12, 15, 1, 0, 0);
        let rep_zero_today = compute_forecast_at(
            2026,
            12,
            now_01,
            &rows,
            empty_dims(),
            &BudgetConfig::default(),
        );
        // Rates must remain $2.00/day (never diluted by partial Dec 15!)
        assert_eq!(rep_zero_today.totals.elapsed_days, 14);
        assert_eq!(rep_zero_today.totals.remaining_days, 16);
        assert_eq!(rep_zero_today.totals.last_7d_daily_avg_usd, 2.0);
        assert_eq!(rep_zero_today.totals.mtd_daily_avg_usd, 2.0);
        assert_eq!(rep_zero_today.totals.blended_daily_rate_usd, 2.0);
        // Projection = 28.0 + 2.0 * (16 + 23/24) = 61.9167 (NOT diluted down to ~$55!)
        assert!((rep_zero_today.totals.projected_usd - 61.9167).abs() < 1e-3);

        // Case B: 01:00 UTC on Dec 15 with proportional 1h spend ($2 / 24 = $0.083333...).
        let mut rows_with_1h = rows.clone();
        rows_with_1h.push(d_row("2026-12-15", 2.0 / 24.0, 1));
        let rep_prop = compute_forecast_at(
            2026,
            12,
            now_01,
            &rows_with_1h,
            empty_dims(),
            &BudgetConfig::default(),
        );
        assert_eq!(rep_prop.totals.blended_daily_rate_usd, 2.0);
        // Exact month pace: 31 * $2.00 = $62.00!
        assert!((rep_prop.totals.projected_usd - 62.0).abs() < 1e-3);
    }

    #[test]
    fn mid_month_projection_band_and_budget_crossing_date() {
        // Dec 1..10 @ $1.00, Dec 11..15 completed (if tested at end of Dec 15 or start of Dec 16 UTC!)
        // Check at 2026-12-16 00:00:00Z -> Dec 1..15 are 15 completed days ($20.00 completed),
        // today = Dec 16 with remaining = 15 full days + 1.0 (all of Dec 16 remaining) = 16.0 effective days.
        let mut rows = Vec::new();
        for d in 1..=10 {
            rows.push(d_row(&format!("2026-12-{:02}", d), 1.0, 10));
        }
        for d in 11..=15 {
            rows.push(d_row(&format!("2026-12-{:02}", d), 2.0, 20));
        }
        let now = utc_at(2026, 12, 16, 0, 0, 0);
        let budget = BudgetConfig {
            monthly_usd: Some(40.0),
            warn_pct: 80.0,
            scopes: vec![],
        };

        let rep = compute_forecast_at(2026, 12, now, &rows, empty_dims(), &budget);
        assert_eq!(rep.totals.mtd_usd, 20.0);
        assert_eq!(rep.totals.elapsed_days, 15);
        assert_eq!(rep.totals.remaining_days, 15);
        assert_eq!(rep.totals.today_remaining_fraction, 1.0);
        assert!((rep.totals.blended_daily_rate_usd - 1.6).abs() < 1e-4);
        // 20 + 16.0 * 1.6 = 45.60
        assert!((rep.totals.projected_usd - 45.6).abs() < 1e-4);
        assert!(!rep.totals.low_confidence);
        assert!(rep.totals.band_low_usd >= rep.totals.mtd_usd);
        assert!(rep.totals.band_high_usd > rep.totals.projected_usd);
        assert_eq!(rep.series.len(), 31);

        let g = rep.budgets.global.expect("global budget");
        assert_eq!(g.state, BudgetState::Over);
        // Needed = $20 @ $1.6/day = 12.5 days from Dec 16 00:00Z (today consumes 1.0 day -> 11.5 remaining -> ceil 12 days after Dec 16 = Dec 28)
        assert_eq!(g.estimated_cross_date.as_deref(), Some("2026-12-28"));
    }

    #[test]
    fn start_of_month_falls_back_to_prev_month_last_7_days_with_low_confidence() {
        let mut rows = Vec::new();
        for d in 24..=30 {
            rows.push(d_row(&format!("2026-11-{:02}", d), 2.0, 5));
        }
        // Day 1 at 12:00 UTC with $1.00 spent so far -> 0 completed days, 30.5 effective remaining days.
        rows.push(d_row("2026-12-01", 1.0, 2));

        let now = utc_at(2026, 12, 1, 12, 0, 0);
        let rep = compute_forecast_at(2026, 12, now, &rows, empty_dims(), &BudgetConfig::default());
        assert!(rep.totals.low_confidence);
        assert!(rep.totals.used_prev_month_fallback);
        assert_eq!(rep.totals.prev_month_last_7d_daily_avg_usd, 2.0);
        assert_eq!(rep.totals.blended_daily_rate_usd, 2.0);
        // 1.00 + (30 + 0.5) * 2.00 = 62.00
        assert!((rep.totals.projected_usd - 62.0).abs() < 1e-4);
    }

    #[test]
    fn zero_usage_past_month_and_all_budget_states_plus_movers() {
        let now = utc_at(2026, 12, 10, 12, 0, 0);
        let zero_rep = compute_forecast_at(
            2026,
            12,
            now,
            &[],
            empty_dims(),
            &BudgetConfig {
                monthly_usd: Some(25.0),
                warn_pct: 80.0,
                scopes: vec![],
            },
        );
        assert_eq!(zero_rep.totals.mtd_usd, 0.0);
        assert_eq!(zero_rep.totals.projected_usd, 0.0);
        assert_eq!(zero_rep.totals.band_low_usd, 0.0);
        assert_eq!(zero_rep.totals.band_high_usd, 0.0);
        assert!(zero_rep.totals.low_confidence);
        assert_eq!(zero_rep.budgets.global.unwrap().state, BudgetState::Ok);

        // Past month check -> remaining_days = 0
        let nov_rows = vec![d_row("2026-11-15", 12.0, 50)];
        let nov_rep = compute_forecast_at(
            2026,
            11,
            now,
            &nov_rows,
            empty_dims(),
            &BudgetConfig::default(),
        );
        assert_eq!(nov_rep.totals.remaining_days, 0);
        assert_eq!(nov_rep.totals.today_remaining_fraction, 0.0);
        assert_eq!(nov_rep.totals.mtd_usd, 12.0);
        assert_eq!(nov_rep.totals.projected_usd, 12.0);

        // Completed days Dec 1..14 analyzed at 2026-12-15 00:00:00Z
        let mut dim_combos = Vec::new();
        let mut daily = Vec::new();
        for d in 1..=7 {
            let day = format!("2026-12-{:02}", d);
            daily.push(d_row(&day, 1.0, 5));
            dim_combos.push(DimensionDailyCostRow {
                id: "fast".into(),
                label: "fast".into(),
                day,
                cost_usd: 1.0,
                saved_cost_usd: 0.25,
                requests: 5,
            });
        }
        for d in 8..=14 {
            let day = format!("2026-12-{:02}", d);
            daily.push(d_row(&day, 3.0, 10));
            dim_combos.push(DimensionDailyCostRow {
                id: "fast".into(),
                label: "fast".into(),
                day,
                cost_usd: 3.0,
                saved_cost_usd: 0.5,
                requests: 10,
            });
        }
        // Dec 15 00:00Z: MTD=$28, completed_days=14, effective_remaining=17.0, rate=2.7 => proj=$73.90
        let budget = BudgetConfig {
            monthly_usd: Some(25.0),
            warn_pct: 80.0,
            scopes: vec![BudgetScopeConfig {
                kind: BudgetScopeKind::Combo,
                id: "fast".into(),
                monthly_usd: 85.0,
                warn_pct: None,
            }],
        };
        let as_of = utc_at(2026, 12, 15, 0, 0, 0);
        let rep = compute_forecast_at(
            2026,
            12,
            as_of,
            &daily,
            DimensionInputs {
                gateways: &[],
                combos: &dim_combos,
                providers: &[],
                virtual_keys: &[],
            },
            &budget,
        );
        let g = rep.budgets.global.unwrap();
        assert_eq!(g.state, BudgetState::Exceeded);
        assert_eq!(g.estimated_cross_date.as_deref(), Some("2026-12-13"));
        assert_eq!(rep.budgets.scopes[0].state, BudgetState::Warn);

        let fast_row = &rep.breakdowns.combos[0];
        assert_eq!(fast_row.last_7d_usd, 21.0);
        assert_eq!(fast_row.prev_7d_usd, 7.0);
        assert_eq!(fast_row.change_pct, Some(200.0));
        assert!((fast_row.saved_cost_usd - (7.0 * 0.25 + 7.0 * 0.5)).abs() < 1e-4);
    }
}
