//! The `models` toolset's call (`models_pick`): which of the models a chat may use are the best
//! value for a kind of job. A child of `chat`, as `hiring` is; the scores are `arena`'s and the
//! frontier is `picking`'s.

use super::*;
use crate::inference::list_failure;
use crate::openrouter::Price;
use crate::picking::{self, Candidate, Cost};

impl Chat {
    /// The `models_pick` of a chat with `settings`: for `task`, the frontier of the models its
    /// team can call on OpenRouter, scored on LMArena's board (`arena`), as JSON with money in
    /// dollars. A board that can't be read, or a chat in no team, is an error result; hiring
    /// works without a pick.
    pub(super) async fn pick_models(
        &self,
        settings: &sessions::Settings,
        task: &'static arena::Task,
    ) -> Outcome {
        let Some(team) = settings.team else {
            return Outcome::error(format!("not run: {NOT_IN_TEAM}"));
        };
        let scores = match self.env.arena.scores(task).await {
            Ok(scores) => scores,
            Err(err) => {
                return Outcome::error(format!(
                    "{err}. Hire as you would without it: agents_overview lists the models you \
                     may use."
                ));
            }
        };
        let mut notes = Vec::new();
        let mut candidates = Vec::new();
        let openrouter = providers::find("openrouter").expect("OpenRouter is registered");
        let route = Route {
            team,
            provider: openrouter,
            machine: None,
        };
        match self.inference.ready(&route) {
            Err(why) => notes.push(format!("{}: {why}", openrouter.label)),
            Ok(()) => match self.inference.models(team, openrouter).await {
                Err(err) => notes.push(list_failure(openrouter.label, &err)),
                Ok(listed) => {
                    // A `:variant` route is its model's, and `:free` ones have daily limits a
                    // hire runs into; one that can't take tools can't be hired.
                    let hireable = listed.models.into_iter().filter(|model| {
                        !model.id.contains(':') && model.supports_tools != Some(false)
                    });
                    candidates.extend(hireable.map(|model| Candidate {
                        score: scores.rated(&model.id, &model.name).cloned(),
                        cost: cost(model.prices.as_ref()),
                        window: model.context_length,
                        choice: tools::ModelChoice {
                            provider: openrouter.id.to_owned(),
                            model: model.id,
                            on: None,
                        },
                    }));
                }
            },
        }
        let picked = picking::frontier(candidates, task.board.threshold());
        // As precise as the threshold that tells two scores apart.
        let shown = |low: f64| match task.board {
            arena::Board::Agent => (low * 1_000.0).round() / 1_000.0,
            _ => low.round(),
        };
        let best = picked
            .options
            .iter()
            .filter_map(|option| option.score.as_ref())
            .map(|score| score.low)
            .fold(f64::NEG_INFINITY, f64::max);
        let options: Vec<Value> = picked
            .options
            .iter()
            .map(|option| {
                let mut row = json!({ "model": option.choice });
                if let Some(score) = &option.score {
                    row["arena"] = json!(score.name);
                    row["score"] = json!(shown(score.low));
                    row["gap"] = json!(shown(score.low - best));
                    if score.from_overall {
                        row["from_overall"] = json!(true);
                    }
                    if let Some(usd) = score.usd_per_task {
                        row["arena_usd_per_task"] = json!(format!("{usd:.3}"));
                    }
                    if let Some(tokens) = score.output_tokens_per_task {
                        // A median of counts: whole, and never negative.
                        row["arena_output_tokens_per_task"] = json!(tokens.round() as u64);
                    }
                }
                if let Cost::Priced { prompt, reply } = option.cost {
                    row["usd_per_million_prompt_tokens"] = json!(prompt.to_string());
                    row["usd_per_million_reply_tokens"] = json!(reply.to_string());
                }
                row["window_tokens"] = json!(option.window);
                row
            })
            .collect();
        if picked.unpriced > 0 {
            notes.push(format!(
                "{} rated models have no fixed price, so they aren't ranked",
                picked.unpriced
            ));
        }
        let mut shown_scores = picked.options.iter().filter_map(|o| o.score.as_ref());
        if shown_scores.any(|score| score.from_overall) {
            notes.push(format!(
                "from_overall: the model has under {} votes for {}, so its score is the board's \
                 overall",
                arena::MIN_VOTES,
                task.name
            ));
        }
        let result = json!({
            "task": task.name,
            "board": task.board.label(),
            "published": scores.published,
            "source": arena::CREDIT,
            "score": task.board.scale(),
            "gap": "its score minus the best option's",
            "options": options,
            "unrated": picked.unrated,
            "notes": notes,
        });
        Outcome::ok(result.to_string())
    }
}

/// What a model costs, from its list prices: unpriced when they are unknown or vary.
fn cost(prices: Option<&crate::openrouter::TokenPrices>) -> Cost {
    match prices.map(|prices| (prices.prompt, prices.completion)) {
        Some((
            Price::PerMillionTokens { usd_nanos: prompt },
            Price::PerMillionTokens { usd_nanos: reply },
        )) => Cost::Priced { prompt, reply },
        _ => Cost::Unpriced,
    }
}
