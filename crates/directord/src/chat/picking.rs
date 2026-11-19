//! The `models` toolset's call (`models_pick`): which of the models a chat may use are the best
//! value for a kind of job. A child of `chat`, as `hiring` is; the scores are `arena`'s and the
//! frontier is `picking`'s.

use director_machine::harness::{HarnessKind, HarnessReport};

use super::*;
use crate::arena::TaskScores;
use crate::inference::list_failure;
use crate::openrouter::{Price, TokenPrices};
use crate::picking::{self, Candidate, Cost, Mark};
use crate::pricing;
use crate::providers::{Dialect, Pricing, Wire};
use crate::visibility;

/// What a pick says of its Claude Code and Codex rows.
const WORKERS_ONLY: &str = "Claude Code or Codex on your machine, signed in to its owner's \
    subscription: no budget is spent. Only a worker can use one, hired with machine and folders \
    there (agents_overview's harnesses); llm_map can't.";

impl Chat {
    /// The `models_pick` of a chat with `settings`: for `task`, the frontier of the models its
    /// team can call (every provider it has a key for, the owner's Ollama, the models its
    /// machines and those shared with it offer now), scored on LMArena's board (`arena`); its own
    /// model and the user's tiers alongside; and the Claude Code and Codex models of the user's
    /// machines apart, since only a worker there can use them. JSON, money in dollars. A board
    /// that can't be read, or a chat in no team, is an error result: hiring works without a pick.
    pub(super) async fn pick_models(
        &self,
        settings: &sessions::Settings,
        task: &'static arena::Task,
    ) -> rusqlite::Result<Outcome> {
        let (Some(user), Some(team)) = (settings.user, settings.team) else {
            return Ok(Outcome::error(format!("not run: {NOT_IN_TEAM}")));
        };
        let scores = match self.env.arena.scores(task).await {
            Ok(scores) => scores,
            Err(err) => {
                return Ok(Outcome::error(format!(
                    "{err}. Hire as you would without it: agents_overview lists your model, the \
                     tiers and pinned models."
                )));
            }
        };
        let (tiers, rules, own, shared) = self
            .db
            .call(move |conn| {
                let own: Vec<OnMachine> = conn
                    .prepare("SELECT id, name, os FROM machines WHERE user_id = ?1 ORDER BY name")?
                    .query_map([user.0], |row| {
                        Ok(OnMachine {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            os: row.get(2)?,
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                let own = own
                    .into_iter()
                    .map(|machine| Ok((machines::harnesses(conn, machine.id)?, machine)))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let shared = agents::shared_machines(conn, user, team.id)?;
                let rules = visibility::load(conn, user)?.rules;
                Ok((tiers::load(conn, user)?, rules, own, shared))
            })
            .await?;
        // Each machine a model may run on, with the name a choice gives it (`on`).
        let model_machines: Vec<(OnMachine, String)> = own
            .iter()
            .map(|(_, machine)| (machine.clone(), machine.name.clone()))
            .chain(
                shared
                    .iter()
                    .map(|shared| (shared.machine.clone(), agents::shared_label(shared))),
            )
            .collect();
        // The chat's own model, and the user's tiers.
        let own_model = match &settings.model_machine {
            Ok(machine) => Some(tools::ModelChoice {
                provider: settings.provider.clone(),
                model: settings.model.clone(),
                on: machine.as_ref().map(|machine| {
                    let label = model_machines.iter().find(|(m, _)| m.id == machine.id);
                    label.map_or_else(|| machine.name.clone(), |(_, label)| label.clone())
                }),
            }),
            Err(_) => None,
        };
        let marks: Vec<(Mark, tools::ModelChoice)> = own_model
            .map(|choice| (Mark::Yours, choice))
            .into_iter()
            .chain(Tier::ALL.into_iter().filter_map(|tier| {
                let choice = tiers.get(tier)?.clone();
                Some((Mark::Tier(tier), choice))
            }))
            .collect();
        let mut notes = Vec::new();
        let mut listed = self.provider_models(team, &scores, &mut notes).await;
        for (machine, label) in &model_machines {
            if self.env.machines.offered(machine.id).is_none() {
                continue;
            }
            match self.inference.machine_models(machine).await {
                Err(err) => notes.push(list_failure(label, &err)),
                Ok(models) => listed.extend(models.models.into_iter().map(|model| Listed {
                    candidate: Candidate {
                        score: rated_local(&scores, &model.id, &model.name),
                        cost: Cost::Free,
                        window: model.context_length,
                        marks: Vec::new(),
                        choice: tools::ModelChoice {
                            provider: providers::MACHINE_PROVIDER.to_owned(),
                            model: model.id,
                            on: Some(label.clone()),
                        },
                    },
                    group: model.group,
                    family: model.family,
                })),
            }
        }
        // What the user hid in the model picker is left out, but for their own choices. The
        // picker hides no Claude Code or Codex model, so neither does this.
        let mut workers = harness_models(&own, &scores);
        let mut hidden = 0;
        let mut candidates = Vec::new();
        for Listed {
            candidate,
            group,
            family,
        } in listed
        {
            let choice = &candidate.choice;
            let chosen = marks.iter().any(|(_, mark)| names(mark, choice));
            let (provider, model) = (&choice.provider, &choice.model);
            match chosen || visibility::is_shown(&rules, provider, group.as_deref(), &family, model)
            {
                true => candidates.push(candidate),
                false => hidden += 1,
            }
        }
        if hidden > 0 {
            notes.push(format!(
                "models hidden in the model picker, not listed: {hidden}"
            ));
        }
        for (mark, choice) in marks {
            let same = |candidate: &&mut Candidate| names(&choice, &candidate.choice);
            match candidates.iter_mut().chain(workers.iter_mut()).find(same) {
                Some(candidate) => candidate.marks.push(mark),
                None => notes.push(format!(
                    "{}, {} {}, isn't among the models the team can call now",
                    mark_text(mark),
                    choice.provider,
                    choice.model
                )),
            }
        }
        let picked = picking::frontier(candidates, task.board.threshold());
        let shown = |low: f64| match task.board {
            // As precise as the threshold that tells two scores apart.
            arena::Board::Agent => (low * 1_000.0).round() / 1_000.0,
            _ => low.round(),
        };
        let best = picked
            .options
            .iter()
            .filter_map(|option| option.score.as_ref())
            .map(|score| score.low)
            .fold(f64::NEG_INFINITY, f64::max);
        let row = |candidate: &Candidate| {
            let mut row = json!({ "model": candidate.choice });
            if !candidate.marks.is_empty() {
                let marks: Vec<&str> = candidate.marks.iter().map(|&m| mark_text(m)).collect();
                row["as"] = json!(marks.join(", "));
            }
            if let Some(score) = &candidate.score {
                row["arena"] = json!(score.name);
                row["score"] = json!(shown(score.low));
                if best.is_finite() {
                    row["gap"] = json!(shown(score.low - best));
                }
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
            match candidate.cost {
                Cost::Free => row["free"] = json!(true),
                Cost::Priced { prompt, reply } => {
                    row["usd_per_million_prompt_tokens"] = json!(prompt.to_string());
                    row["usd_per_million_reply_tokens"] = json!(reply.to_string());
                }
                Cost::Unpriced => {}
            }
            row["window_tokens"] = json!(candidate.window);
            row
        };
        workers.retain(|worker| worker.score.is_some() || !worker.marks.is_empty());
        workers.sort_by(|a, b| {
            let low = |c: &Candidate| c.score.as_ref().map_or(f64::NEG_INFINITY, |s| s.low);
            low(b).total_cmp(&low(a))
        });
        workers.truncate(picking::MAX_OPTIONS);
        if picked.unpriced > 0 {
            notes.push(format!(
                "{} rated models have no fixed price, so they aren't ranked",
                picked.unpriced
            ));
        }
        let mut shown_scores = picked
            .options
            .iter()
            .chain(&picked.yours)
            .chain(&workers)
            .filter_map(|o| o.score.as_ref());
        if shown_scores.any(|score| score.from_overall) {
            notes.push(format!(
                "from_overall: the model has under {} votes for {}, so its score is the board's \
                 overall",
                arena::MIN_VOTES,
                task.name
            ));
        }
        let mut result = json!({
            "task": task.name,
            "board": task.board.label(),
            "published": scores.published,
            "source": arena::CREDIT,
            "score": task.board.scale(),
            "gap": "its score minus the best option's",
            "options": picked.options.iter().map(row).collect::<Vec<_>>(),
            "unrated": picked.unrated,
            "notes": notes,
        });
        if !picked.yours.is_empty() {
            result["yours"] = picked.yours.iter().map(row).collect();
        }
        if !workers.is_empty() {
            result["workers_only"] = json!({
                "note": WORKERS_ONLY,
                "models": workers.iter().map(row).collect::<Vec<_>>(),
            });
        }
        Ok(Outcome::ok(result.to_string()))
    }

    /// The models of each provider the team has a key for, and the owner's Ollama, that a hire
    /// can use, scored on `scores`. A list that can't be read is a note.
    async fn provider_models(
        &self,
        team: Team,
        scores: &TaskScores,
        notes: &mut Vec<String>,
    ) -> Vec<Listed> {
        let mut candidates = Vec::new();
        for provider in providers::all() {
            if matches!(provider.base, Base::Machine | Base::Harness(_)) {
                continue;
            }
            let route = Route {
                team,
                provider,
                machine: None,
            };
            if self.inference.ready(&route).is_err() {
                continue;
            }
            let listed = match self.inference.models(team, provider).await {
                Ok(listed) => listed,
                Err(err) => {
                    notes.push(list_failure(provider.label, &err));
                    continue;
                }
            };
            let openrouter = provider.wire == Wire::ChatCompletions(Dialect::OpenRouter);
            for model in listed.models {
                // On OpenRouter, a `:variant` route is its model's, and `:free` ones have daily
                // limits a hire runs into; a model that can't take tools can't be hired.
                if openrouter && model.id.contains(':') || model.supports_tools == Some(false) {
                    continue;
                }
                // Anthropic's and OpenAI's models by the catalog entry they are priced as.
                let score = match (&model.priced_as, openrouter) {
                    (Some(entry), _) => scores.rated(entry, &model.name).cloned(),
                    (None, true) => scores.rated(&model.id, &model.name).cloned(),
                    (None, false) => rated_local(scores, &model.id, &model.name),
                };
                candidates.push(Listed {
                    candidate: Candidate {
                        score,
                        cost: match provider.pricing {
                            Pricing::Free => Cost::Free,
                            _ => cost(model.prices.as_ref()),
                        },
                        window: model.context_length,
                        marks: Vec::new(),
                        choice: tools::ModelChoice {
                            provider: provider.id.to_owned(),
                            model: model.id,
                            on: None,
                        },
                    },
                    group: model.group,
                    family: model.family,
                });
            }
        }
        candidates
    }
}

/// A candidate and where it sits in its provider's tree: what visibility rules match.
struct Listed {
    candidate: Candidate,
    group: Option<String>,
    family: String,
}

/// Whether `choice`, a tier's or the chat's own, names `candidate`: the same provider and model,
/// and the same machine, except for Claude Code and Codex, whose machine is the hire's.
fn names(choice: &tools::ModelChoice, candidate: &tools::ModelChoice) -> bool {
    let harness = providers::find(&choice.provider)
        .is_some_and(|provider| matches!(provider.base, Base::Harness(_)));
    candidate.provider == choice.provider
        && candidate.model == choice.model
        && (harness || candidate.on == choice.on)
}

/// The score of a model a model server lists, whose tag is part of its name: "qwen3.6:27b" is
/// Qwen3.6-27B.
fn rated_local(scores: &TaskScores, id: &str, name: &str) -> Option<arena::Score> {
    scores.rated(&id.replace(':', "-"), name).cloned()
}

/// The Claude Code and Codex models of the user's machines (`own`, each with its last report),
/// those whose report names no problem, scored on `scores`, online or not: a hire on an offline
/// machine waits for it, as any does. Claude Code lists some by a family alias ("opus"), so its
/// display name ("Opus 5.5") scores it, as Anthropic names it.
fn harness_models(own: &[(Vec<HarnessReport>, OnMachine)], scores: &TaskScores) -> Vec<Candidate> {
    let mut models = Vec::new();
    for (reports, machine) in own {
        for report in reports.iter().filter(|report| report.problems.is_empty()) {
            let provider = match report.kind {
                HarnessKind::Claude => providers::CLAUDE_CODE_PROVIDER,
                HarnessKind::Codex => providers::CODEX_PROVIDER,
            };
            for model in &report.models {
                let score = match report.kind {
                    HarnessKind::Claude => {
                        let named = model.label.to_lowercase().starts_with("claude");
                        let name = match named {
                            true => model.label.clone(),
                            false => format!("Claude {}", model.label),
                        };
                        scores.rated(&pricing::anthropic_slug(&model.id), &name)
                    }
                    HarnessKind::Codex => scores.rated(&model.id, &model.label),
                };
                models.push(Candidate {
                    choice: tools::ModelChoice {
                        provider: provider.to_owned(),
                        model: model.id.clone(),
                        on: Some(machine.name.clone()),
                    },
                    cost: Cost::Free,
                    window: None,
                    marks: Vec::new(),
                    score: score.cloned(),
                });
            }
        }
    }
    models
}

/// What a row says a marked model is.
fn mark_text(mark: Mark) -> &'static str {
    match mark {
        Mark::Yours => "your model",
        Mark::Tier(Tier::Fast) => "fast tier",
        Mark::Tier(Tier::Standard) => "standard tier",
        Mark::Tier(Tier::Strong) => "strong tier",
    }
}

/// What a model costs, from its list prices: unpriced when they are unknown or vary.
fn cost(prices: Option<&TokenPrices>) -> Cost {
    match prices.map(|prices| (prices.prompt, prices.completion)) {
        Some((
            Price::PerMillionTokens { usd_nanos: prompt },
            Price::PerMillionTokens { usd_nanos: reply },
        )) => Cost::Priced { prompt, reply },
        _ => Cost::Unpriced,
    }
}
