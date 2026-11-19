//! Choosing a model for a kind of job (`models_pick`): the cost/quality frontier of the models a
//! hirer may use, drawn as the user's Pi draws it (`plans/model-picking.md`). Pure: no I/O.

use crate::arena::Score;
use crate::money::UsdNanos;
use crate::tools::ModelChoice;

/// Most options a pick lists.
pub const MAX_OPTIONS: usize = 5;

/// A model a pick may name, with what it costs and how it scores.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    /// As `agents_delegate` and `llm_map` take it.
    pub choice: ModelChoice,
    pub cost: Cost,
    /// Its context window in tokens, when known.
    pub window: Option<u32>,
    /// Its score for the task (`arena::TaskScores::rated`); `None`: not rated for it.
    pub score: Option<Score>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cost {
    /// List prices per million prompt and reply tokens.
    Priced { prompt: UsdNanos, reply: UsdNanos },
    /// No fixed price: a router's, which depends on the model it picks.
    Unpriced,
}

impl Cost {
    /// The price a frontier is drawn on: per million tokens, 3 prompt to 1 reply (Artificial
    /// Analysis's blend), times 4, so it stays whole.
    fn blended(self) -> Option<i128> {
        match self {
            Cost::Priced { prompt, reply } => {
                Some(3 * i128::from(prompt.nanos()) + i128::from(reply.nanos()))
            }
            Cost::Unpriced => None,
        }
    }
}

/// What a pick shows.
#[derive(Debug, PartialEq)]
pub struct Picked {
    /// Cheapest first, each scoring more than the one before by over the board's threshold.
    pub options: Vec<Candidate>,
    /// Candidates with no score for the task.
    pub unrated: usize,
    /// Rated candidates with no fixed price.
    pub unpriced: usize,
}

/// The frontier of `candidates` (Pi's `pick`): the priced, rated ones by blended price, each kept
/// only when its score beats the last one kept by more than `threshold`; ties of price go to the
/// higher score, then the lower provider and model. Past `MAX_OPTIONS`, the cheapest and the best
/// are kept and the rest sampled evenly between.
pub fn frontier(candidates: Vec<Candidate>, threshold: f64) -> Picked {
    let mut unrated = 0;
    let mut unpriced = 0;
    let mut ranked = Vec::new();
    for candidate in candidates {
        match (&candidate.score, candidate.cost.blended()) {
            (None, _) => unrated += 1,
            (Some(_), None) => unpriced += 1,
            (Some(score), Some(price)) => ranked.push((price, score.low, candidate)),
        }
    }
    ranked.sort_by(|(price_a, low_a, a), (price_b, low_b, b)| {
        price_a
            .cmp(price_b)
            .then_with(|| low_b.total_cmp(low_a))
            .then_with(|| a.choice.provider.cmp(&b.choice.provider))
            .then_with(|| a.choice.model.cmp(&b.choice.model))
    });
    let mut line: Vec<Candidate> = Vec::new();
    let mut top = f64::NEG_INFINITY;
    for (_, low, candidate) in ranked {
        if low > top + threshold {
            top = low;
            line.push(candidate);
        }
    }
    Picked {
        options: sample(line, MAX_OPTIONS),
        unrated,
        unpriced,
    }
}

/// At most `k` of `line`: its first and last and the rest evenly between; with room for one,
/// the last.
fn sample<T>(line: Vec<T>, k: usize) -> Vec<T> {
    let n = line.len();
    if n <= k {
        return line;
    }
    if k < 2 {
        return line.into_iter().skip(n - k).collect();
    }
    // Index i * (n - 1) / (k - 1), rounded half up: distinct, since n > k.
    let picked: Vec<usize> = (0..k)
        .map(|i| (2 * i * (n - 1) + (k - 1)) / (2 * (k - 1)))
        .collect();
    line.into_iter()
        .enumerate()
        .filter(|(i, _)| picked.contains(i))
        .map(|(_, item)| item)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prices in nanodollars per million tokens; `None` for a router's.
    fn candidate(model: &str, prices: Option<(i64, i64)>, low: Option<f64>) -> Candidate {
        let usd = |nanos| UsdNanos::from_nanos(nanos).unwrap();
        Candidate {
            choice: ModelChoice {
                provider: "openrouter".into(),
                model: model.into(),
                on: None,
            },
            cost: prices.map_or(Cost::Unpriced, |(prompt, reply)| Cost::Priced {
                prompt: usd(prompt),
                reply: usd(reply),
            }),
            window: None,
            score: low.map(|low| Score {
                name: format!("{model} (High)"),
                low,
                votes: 1_000.0,
                from_overall: false,
                usd_per_task: None,
                output_tokens_per_task: None,
            }),
        }
    }

    fn models(picked: &Picked) -> Vec<&str> {
        let models = picked.options.iter();
        models.map(|option| option.choice.model.as_str()).collect()
    }

    #[test]
    fn nothing_rated_or_priced_is_no_option_but_is_counted() {
        let picked = frontier(vec![], 2.0);
        assert_eq!(
            (models(&picked).len(), picked.unrated, picked.unpriced),
            (0, 0, 0)
        );
        let picked = frontier(
            vec![
                candidate("a/unrated", Some((1, 1)), None),
                candidate("a/router", None, Some(1500.0)),
                candidate("a/both", None, None),
            ],
            2.0,
        );
        assert!(models(&picked).is_empty());
        assert_eq!((picked.unrated, picked.unpriced), (2, 1));
    }

    #[test]
    fn each_dearer_option_scores_more_than_the_threshold_better() {
        let picked = frontier(
            vec![
                candidate("a/best", Some((10_000, 40_000)), Some(1450.0)),
                candidate("a/cheap", Some((100, 400)), Some(1300.0)),
                // Dearer, and within the threshold of the one before.
                candidate("a/close", Some((200, 800)), Some(1302.0)),
                candidate("a/mid", Some((1_000, 4_000)), Some(1400.0)),
                // Dearer and worse.
                candidate("a/worse", Some((5_000, 20_000)), Some(1350.0)),
            ],
            2.0,
        );
        assert_eq!(models(&picked), ["a/cheap", "a/mid", "a/best"]);
    }

    #[test]
    fn the_blend_weighs_a_prompt_token_three_times_a_reply_token() {
        // 3 * 1 + 9 = 12 against 3 * 3 + 1 = 10: the second is cheaper, though its prompt isn't.
        let picked = frontier(
            vec![
                candidate("a/cheap-prompt", Some((1, 9)), Some(1400.0)),
                candidate("a/cheap-reply", Some((3, 1)), Some(1300.0)),
            ],
            2.0,
        );
        assert_eq!(models(&picked), ["a/cheap-reply", "a/cheap-prompt"]);
    }

    #[test]
    fn at_one_price_the_better_score_wins_then_the_lower_id() {
        let picked = frontier(
            vec![
                candidate("b/same", Some((1, 1)), Some(1300.0)),
                candidate("a/lower", Some((1, 1)), Some(1200.0)),
                candidate("a/same", Some((1, 1)), Some(1300.0)),
            ],
            2.0,
        );
        assert_eq!(models(&picked), ["a/same"]);
    }

    #[test]
    fn a_long_line_keeps_its_cheapest_and_best_and_samples_between() {
        let line: Vec<Candidate> = (0..9)
            .map(|i| {
                let price = 10_i64.pow(i);
                let low = 1000.0 + 10.0 * f64::from(i);
                candidate(&format!("a/m{i}"), Some((price, price)), Some(low))
            })
            .collect();
        let picked = frontier(line, 2.0);
        assert_eq!(models(&picked), ["a/m0", "a/m2", "a/m4", "a/m6", "a/m8"]);
        assert_eq!(sample(vec![1, 2, 3], 1), [3]);
        assert_eq!(sample(vec![1, 2, 3, 4, 5, 6, 7], 5), [1, 3, 4, 6, 7]);
    }

    #[test]
    fn every_frontier_costs_more_and_scores_better_at_each_step() {
        // A fixed linear congruential sequence, so a failure can be rerun.
        let mut seed: u64 = 0x5eed;
        let mut next = |below: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % below
        };
        for _ in 0..500 {
            let candidates: Vec<Candidate> = (0..next(40))
                .map(|i| {
                    let prices = (next(10) > 0).then(|| (next(50) as i64, next(50) as i64));
                    let low = (next(10) > 0).then(|| 1000.0 + next(60) as f64);
                    candidate(&format!("a/m{i}"), prices, low)
                })
                .collect();
            let rated: Vec<(i128, f64)> = candidates
                .iter()
                .filter_map(|c| Some((c.cost.blended()?, c.score.as_ref()?.low)))
                .collect();
            let picked = frontier(candidates, 2.0);
            let steps: Vec<(i128, f64)> = picked
                .options
                .iter()
                .map(|c| (c.cost.blended().unwrap(), c.score.as_ref().unwrap().low))
                .collect();
            assert!(steps.len() <= MAX_OPTIONS);
            for pair in steps.windows(2) {
                assert!(pair[1].0 > pair[0].0, "{steps:?}");
                assert!(pair[1].1 > pair[0].1 + 2.0, "{steps:?}");
            }
            if let (Some(first), Some(last)) = (steps.first(), steps.last()) {
                let cheapest = rated.iter().map(|r| r.0).min().unwrap();
                let best = rated.iter().map(|r| r.1).fold(f64::MIN, f64::max);
                assert_eq!(first.0, cheapest, "{steps:?}");
                assert!(last.1 >= best - 2.0, "{steps:?}");
            } else {
                assert!(rated.is_empty());
            }
        }
    }
}
