//! Choosing a model for a kind of job (`models_pick`): the cost/quality frontier of the models a
//! hirer may use, drawn as the user's Pi draws it (`plans/model-picking.md`). Pure: no I/O.

use std::cmp::Ordering;

use crate::arena::Score;
use crate::money::UsdNanos;
use crate::tiers::Tier;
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
    /// The hirer's own model, or one of the user's tiers.
    pub marks: Vec<Mark>,
    /// Its score for the task (`arena::TaskScores::rated`); `None`: not rated for it.
    pub score: Option<Score>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cost {
    /// Nothing from a budget: a model on the user's machines, the owner's Ollama, or Claude Code
    /// and Codex on the user's subscriptions.
    Free,
    /// List prices per million prompt and reply tokens.
    Priced { prompt: UsdNanos, reply: UsdNanos },
    /// No fixed price: a router's, which depends on the model it picks.
    Unpriced,
}

impl Cost {
    /// The price a frontier is drawn on: per million tokens, 3 prompt to 1 reply (Artificial
    /// Analysis's blend), times 4, so it stays whole. A free model's is zero.
    fn blended(self) -> Option<i128> {
        match self {
            Cost::Free => Some(0),
            Cost::Priced { prompt, reply } => {
                Some(3 * i128::from(prompt.nanos()) + i128::from(reply.nanos()))
            }
            Cost::Unpriced => None,
        }
    }
}

/// What a candidate is to the hirer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    /// The hirer's own model.
    Yours,
    Tier(Tier),
}

impl Mark {
    /// Its place in a pick's list: the hirer's own model, then the tiers, cheapest first.
    fn rank(self) -> usize {
        match self {
            Mark::Yours => 0,
            Mark::Tier(tier) => {
                let place = Tier::ALL.iter().position(|&t| t == tier);
                1 + place.expect("every tier is in Tier::ALL")
            }
        }
    }
}

/// What a pick shows.
#[derive(Debug, PartialEq)]
pub struct Picked {
    /// The best free one, then the priced ones cheapest first, each scoring more than the one
    /// before by over the board's threshold.
    pub options: Vec<Candidate>,
    /// The marked candidates that aren't options, by their first mark.
    pub yours: Vec<Candidate>,
    /// Candidates with no score for the task.
    pub unrated: usize,
    /// Rated candidates with no fixed price.
    pub unpriced: usize,
}

/// The frontier of `candidates` (Pi's `pick`): the best rated free one, then the priced, rated
/// ones by blended price, each kept only when its score beats the last one kept, the free one
/// included, by more than `threshold`. Ties of price go to the higher score, ties of both to the
/// lower provider and model. Past `MAX_OPTIONS`, the cheapest and the best priced ones are kept
/// and the rest sampled evenly between.
pub fn frontier(candidates: Vec<Candidate>, threshold: f64) -> Picked {
    let mut unrated = 0;
    let mut unpriced = 0;
    let mut marked: Vec<Candidate> = Vec::new();
    let mut free: Option<Candidate> = None;
    let mut ranked = Vec::new();
    for candidate in candidates {
        if !candidate.marks.is_empty() {
            marked.push(candidate.clone());
        }
        let Some(low) = candidate.score.as_ref().map(|score| score.low) else {
            unrated += 1;
            continue;
        };
        match candidate.cost {
            Cost::Unpriced => unpriced += 1,
            Cost::Free => {
                if free
                    .as_ref()
                    .is_none_or(|best| better(&candidate, best).is_gt())
                {
                    free = Some(candidate);
                }
            }
            Cost::Priced { .. } => {
                let price = candidate
                    .cost
                    .blended()
                    .expect("a priced candidate has a price");
                ranked.push((price, low, candidate));
            }
        }
    }
    ranked.sort_by(|(price_a, _, a), (price_b, _, b)| {
        price_a.cmp(price_b).then_with(|| better(b, a))
    });
    let mut line: Vec<Candidate> = Vec::new();
    let mut top = free.as_ref().map_or(f64::NEG_INFINITY, low_of);
    for (_, low, candidate) in ranked {
        if low > top + threshold {
            top = low;
            line.push(candidate);
        }
    }
    let room = MAX_OPTIONS - usize::from(free.is_some());
    let options: Vec<Candidate> = free.into_iter().chain(sample(line, room)).collect();
    marked.retain(|mark| !options.iter().any(|option| option.choice == mark.choice));
    marked.sort_by_key(|candidate| candidate.marks.iter().map(|mark| mark.rank()).min());
    Picked {
        options,
        yours: marked,
        unrated,
        unpriced,
    }
}

fn low_of(candidate: &Candidate) -> f64 {
    candidate
        .score
        .as_ref()
        .map_or(f64::NEG_INFINITY, |score| score.low)
}

/// Greater when `a` scores higher than `b`, or the same with a lower provider and model.
fn better(a: &Candidate, b: &Candidate) -> Ordering {
    low_of(a)
        .total_cmp(&low_of(b))
        .then_with(|| b.choice.provider.cmp(&a.choice.provider))
        .then_with(|| b.choice.model.cmp(&a.choice.model))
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
            marks: Vec::new(),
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

    fn free(model: &str, low: f64) -> Candidate {
        Candidate {
            cost: Cost::Free,
            ..candidate(model, None, Some(low))
        }
    }

    fn models(picked: &Picked) -> Vec<&str> {
        let models = picked.options.iter();
        models.map(|option| option.choice.model.as_str()).collect()
    }

    #[test]
    fn the_best_free_model_comes_first_and_a_priced_one_must_beat_it() {
        let picked = frontier(
            vec![
                free("machine/small", 1300.0),
                free("machine/big", 1350.0),
                candidate("a/cheap", Some((1, 1)), Some(1340.0)),
                candidate("a/close", Some((2, 2)), Some(1352.0)),
                candidate("a/best", Some((9, 9)), Some(1400.0)),
            ],
            2.0,
        );
        assert_eq!(models(&picked), ["machine/big", "a/best"]);
    }

    #[test]
    fn a_marked_model_off_the_frontier_is_listed_as_yours_in_mark_order() {
        let marked = |mut candidate: Candidate, marks: &[Mark]| {
            candidate.marks = marks.to_vec();
            candidate
        };
        let picked = frontier(
            vec![
                marked(
                    candidate("a/strong", Some((9, 9)), Some(1400.0)),
                    &[Mark::Tier(Tier::Strong)],
                ),
                marked(
                    candidate("a/fast", Some((5, 5)), Some(1200.0)),
                    &[Mark::Tier(Tier::Fast)],
                ),
                marked(
                    candidate("a/own", Some((5, 5)), None),
                    &[Mark::Tier(Tier::Standard), Mark::Yours],
                ),
                candidate("a/cheap", Some((1, 1)), Some(1300.0)),
            ],
            2.0,
        );
        // The strong tier is an option, so it isn't listed again.
        assert_eq!(models(&picked), ["a/cheap", "a/strong"]);
        let yours = picked.yours.iter().map(|c| c.choice.model.as_str());
        assert_eq!(yours.collect::<Vec<_>>(), ["a/own", "a/fast"]);
        assert_eq!(picked.unrated, 1);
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
                    let model = format!("a/m{i}");
                    let low = (next(10) > 0).then(|| 1000.0 + next(60) as f64);
                    match next(10) {
                        0 => candidate(&model, None, low),
                        1 => Candidate {
                            cost: Cost::Free,
                            ..candidate(&model, None, low)
                        },
                        _ => {
                            let prices = (1 + next(50) as i64, 1 + next(50) as i64);
                            candidate(&model, Some(prices), low)
                        }
                    }
                })
                .collect();
            let rated: Vec<(i128, f64)> = candidates
                .iter()
                .filter_map(|c| Some((c.cost.blended()?, c.score.as_ref()?.low)))
                .collect();
            let best_free = candidates
                .iter()
                .filter(|c| c.cost == Cost::Free)
                .filter_map(|c| c.score.as_ref())
                .map(|score| score.low)
                .fold(None, |best: Option<f64>, low| {
                    Some(best.map_or(low, |b| b.max(low)))
                });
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
                if let Some(free) = best_free {
                    assert_eq!(first.1, free, "{steps:?}");
                }
                assert!(last.1 >= best - 2.0, "{steps:?}");
            } else {
                assert!(rated.is_empty());
            }
        }
    }
}
