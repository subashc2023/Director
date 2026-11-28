//! The `models` toolset's call (`models_pick`): which of the models a chat may use are the best
//! value for a kind of job. A child of `chat`, as `hiring` is; the scores are `arena`'s and the
//! frontier is `picking`'s.

use director_machine::Outcome;
use director_machine::harness::{HarnessKind, HarnessReport};
use serde_json::json;

use crate::agents;
use crate::arena::{self, TaskScores};
use crate::chat::{Chat, NOT_IN_TEAM};
use crate::inference::{Route, list_failure};
use crate::machines::{self, OnMachine};
use crate::openrouter::{Price, TokenPrices};
use crate::picking::{self, Candidate, Cost, Mark};
use crate::pricing;
use crate::providers::{self, Base, Dialect, Pricing, Wire};
use crate::sessions;
use crate::teams::Team;
use crate::tiers::{self, Tier};
use crate::tools;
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};

    use crate::arena::{self, Arena};
    use crate::chat::test_support::{
        Harness, calls_reply, priced_harness, results, text_reply, vendor_model_prices,
    };
    use crate::chat_completions::fake::{FakeEndpoint, Reply};

    /// OpenRouter's catalog of `(id, name, price per token, takes tools)`, each model's prompt and
    /// reply at that price.
    fn catalog_of(models: &[(&str, &str, &str, bool)]) -> Reply {
        let data: Vec<Value> = models
            .iter()
            .map(|&(id, name, price, tools)| {
                let parameters: &[&str] = if tools { &["tools"] } else { &[] };
                json!({
                    "id": id,
                    "name": name,
                    "context_length": 200000,
                    "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                    "pricing": { "prompt": price, "completion": price },
                    "supported_parameters": parameters,
                })
            })
            .collect();
        Reply::json(200, json!({ "data": data }))
    }

    /// `priced_harness`, reading the leaderboards from `arena`, a fake.
    async fn picking_harness(catalog: Reply, script: Vec<Reply>, arena: &FakeEndpoint) -> Harness {
        let mut h = priced_harness(catalog, script).await;
        let chat = Arc::into_inner(h.chat).expect("no turn holds the chat yet");
        h.chat = Arc::new(chat.with_arena(Arena::new(arena.base.clone())));
        h
    }

    const PICK_AGENT: &str = r#"{"task":"agent"}"#;

    /// The owner's Ollama listing `models`, as a pick asks it after the call that picks: the
    /// harness's account is the operator, whose teams may use it.
    fn ollama_models(models: &[&str]) -> Reply {
        let data: Vec<Value> = models.iter().map(|id| json!({ "id": id })).collect();
        Reply::json(200, json!({ "data": data }))
    }

    #[tokio::test]
    async fn models_pick_lists_the_frontier_of_the_models_the_team_can_hire() {
        let board = arena::tests::board_reply(arena::tests::two_models());
        let arena = FakeEndpoint::start(vec![board]).await;
        let catalog = catalog_of(&[
            ("vendor/model", "Vendor: Model", "0.000001", true),
            (
                "anthropic/claude-fable-5.2",
                "Anthropic: Claude Fable 5.2",
                "0.000015",
                true,
            ),
            ("tencent/hy4", "Tencent: Hy4", "0.0000001", true),
            // Rated and cheaper, but a variant's route, and a model that can't take tools.
            ("tencent/hy4:free", "Tencent: Hy4 (free)", "0", true),
            ("tencent/hy4-preview", "Tencent: Hy4 Preview", "0", false),
            ("acme/router", "Acme: Router", "-1", true),
        ]);
        let script = vec![
            calls_reply(&[("c1", "models_pick", PICK_AGENT)]),
            ollama_models(&[]),
            text_reply("Picked."),
        ];
        let h = picking_harness(catalog, script, &arena).await;

        let got = results(&h.say("Which model for an agent?").await);
        let (_, output, is_error) = &got[0];
        assert!(!is_error, "{output}");
        let pick: Value = serde_json::from_str(output).unwrap();
        assert_eq!(pick["task"], "agent");
        assert_eq!(pick["published"], "2026-11-18");
        assert_eq!(pick["source"], arena::CREDIT);
        assert_eq!(
            pick["options"],
            json!([
                {
                    "model": { "provider": "openrouter", "model": "tencent/hy4", "on": null },
                    "arena": "Hy4 preview",
                    "score": -0.012,
                    "gap": -0.257,
                    "usd_per_million_prompt_tokens": "0.10",
                    "usd_per_million_reply_tokens": "0.10",
                    "window_tokens": 200000,
                },
                {
                    "model": {
                        "provider": "openrouter",
                        "model": "anthropic/claude-fable-5.2",
                        "on": null,
                    },
                    "arena": "Claude Fable 5.2 (Max)",
                    "score": 0.245,
                    "gap": 0.0,
                    "arena_usd_per_task": "9.160",
                    "arena_output_tokens_per_task": 41000,
                    "usd_per_million_prompt_tokens": "15.00",
                    "usd_per_million_reply_tokens": "15.00",
                    "window_tokens": 200000,
                },
            ])
        );
        // The chat's own model and the router have no row on the board.
        assert_eq!(pick["unrated"], 2);
        assert_eq!(arena.seen().len(), 1);
        assert!(
            h.request_tools(1)
                .unwrap()
                .contains(&"models_pick".to_owned())
        );
    }

    #[tokio::test]
    async fn models_pick_returns_the_frontier_and_your_tiers() {
        let board = arena::tests::agent_file(&[
            ("Claude Fable 5.2 (Max)", 0.245, None, None),
            ("Claude Opus 5.5 (High)", 0.126, None, None),
            ("GPT-6.1 Terra (Medium)", 0.040, None, None),
            ("Hy4 preview", -0.012, None, None),
            ("Qwen3.6-27B", -0.05, None, None),
        ]);
        let arena = FakeEndpoint::start(vec![arena::tests::board_reply(board)]).await;
        let catalog = catalog_of(&[
            ("vendor/model", "Vendor: Model", "0.000001", true),
            (
                "anthropic/claude-fable-5.2",
                "Anthropic: Claude Fable 5.2",
                "0.000015",
                true,
            ),
            ("tencent/hy4", "Tencent: Hy4", "0.0000001", true),
        ]);
        let script = vec![
            calls_reply(&[("c1", "models_pick", PICK_AGENT)]),
            ollama_models(&["qwen3.6:27b"]),
            text_reply("Picked."),
        ];
        let h = picking_harness(catalog, script, &arena).await;
        let user = h.user;
        h.db.call(move |conn| {
            // Claude Code lists Opus by its alias; Codex by the model's own id.
            let reports = r#"[
                {"kind":"claude","version":"1","problems":[],"warnings":[],
                 "models":[{"id":"opus","label":"Opus 5.5","efforts":[]}]},
                {"kind":"codex","version":"1","problems":[],"warnings":[],
                 "models":[{"id":"gpt-6.1-terra","label":"GPT-6.1 Terra","efforts":[]}]}
            ]"#;
            conn.execute(
                "INSERT INTO machines (user_id, name, os, token_hash, harnesses_json)
                 VALUES (?1, 'TOWER', 'windows', 'hash', ?2)",
                rusqlite::params![user.0, reports],
            )?;
            let tiers = json!({
                "fast": { "provider": "openrouter", "model": "tencent/hy4" },
                "standard": { "provider": "openrouter", "model": "x/gone" },
                "strong": { "provider": "claude-code", "model": "opus", "on": "TOWER" },
            });
            conn.execute(
                "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                rusqlite::params![user.0, tiers.to_string()],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("Which model for an agent?").await);
        let pick: Value = serde_json::from_str(&got[0].1).unwrap();
        let rows = |list: &Value| -> Vec<(String, Value, Value)> {
            let rows = list.as_array().unwrap().iter();
            let row = |r: &Value| {
                (
                    r["model"]["model"].as_str().unwrap().to_owned(),
                    r["score"].clone(),
                    r["as"].clone(),
                )
            };
            rows.map(row).collect()
        };
        let row = |model: &str, score: Value, mark: Value| (model.to_owned(), score, mark);
        // The owner's Ollama is free, so it comes first, and each priced model beats it.
        assert_eq!(
            rows(&pick["options"]),
            [
                row("qwen3.6:27b", json!(-0.05), Value::Null),
                row("tencent/hy4", json!(-0.012), json!("fast tier")),
                row("anthropic/claude-fable-5.2", json!(0.245), Value::Null),
            ]
        );
        assert_eq!(pick["options"][0]["free"], true);
        assert_eq!(pick["options"][0]["model"]["provider"], "ollama");
        // The chat's own model isn't rated, and isn't an option, so it is listed apart.
        assert_eq!(
            rows(&pick["yours"]),
            [row("vendor/model", Value::Null, json!("your model"))]
        );
        assert_eq!(
            rows(&pick["workers_only"]["models"]),
            [
                row("opus", json!(0.126), json!("strong tier")),
                row("gpt-6.1-terra", json!(0.04), Value::Null),
            ]
        );
        assert_eq!(
            pick["workers_only"]["models"][0]["model"],
            json!({ "provider": "claude-code", "model": "opus", "on": "TOWER" })
        );
        assert_eq!(
            pick["notes"],
            json!([
                "standard tier, openrouter x/gone, isn't among the models the team can call now"
            ])
        );
        assert_eq!(pick["unrated"], 1);
    }

    #[tokio::test]
    async fn models_pick_leaves_out_what_the_picker_hides_but_the_users_own_choices() {
        let board = arena::tests::board_reply(arena::tests::two_models());
        let arena = FakeEndpoint::start(vec![board]).await;
        let catalog = catalog_of(&[
            ("vendor/model", "Vendor: Model", "0.000001", true),
            (
                "anthropic/claude-fable-5.2",
                "Anthropic: Claude Fable 5.2",
                "0.000015",
                true,
            ),
            ("tencent/hy4", "Tencent: Hy4", "0.0000001", true),
        ]);
        let script = vec![
            calls_reply(&[("c1", "models_pick", PICK_AGENT)]),
            ollama_models(&[]),
            text_reply("Picked."),
        ];
        let h = picking_harness(catalog, script, &arena).await;
        let user = h.user;
        h.db.call(move |conn| {
            // Anthropic's and Tencent's models on OpenRouter hidden, and one of them a tier.
            let hidden = |group| {
                json!({ "provider": "openrouter", "group": group, "family": null,
                        "model": null, "shown": false })
            };
            let rules = json!([hidden("anthropic"), hidden("tencent")]);
            conn.execute(
                "INSERT INTO model_visibility (user_id, rules) VALUES (?1, ?2)",
                rusqlite::params![user.0, rules.to_string()],
            )?;
            let tiers = json!({
                "strong": { "provider": "openrouter", "model": "anthropic/claude-fable-5.2" },
            });
            conn.execute(
                "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                rusqlite::params![user.0, tiers.to_string()],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("Which model for an agent?").await);
        let pick: Value = serde_json::from_str(&got[0].1).unwrap();
        let options = pick["options"].as_array().unwrap();
        let models: Vec<&Value> = options.iter().map(|o| &o["model"]["model"]).collect();
        assert_eq!(models, [&json!("anthropic/claude-fable-5.2")]);
        assert_eq!(options[0]["as"], "strong tier");
        assert_eq!(
            pick["notes"],
            json!(["models hidden in the model picker, not listed: 1"])
        );
    }

    #[tokio::test]
    async fn models_pick_scores_a_text_task_in_whole_points_and_marks_an_overall_stand_in() {
        let board = arena::tests::text_file(&[
            ("overall", "Claude Fable 5.2 (Max)", 1500.4, 9_000.0),
            ("overall", "Hy4 preview", 1380.6, 4_000.0),
            ("coding", "Claude Fable 5.2 (Max)", 1520.2, 2_000.0),
            ("coding", "Hy4 preview", 1450.0, 120.0),
        ]);
        let arena = FakeEndpoint::start(vec![arena::tests::board_reply(board)]).await;
        let catalog = catalog_of(&[
            ("vendor/model", "Vendor: Model", "0.000001", true),
            (
                "anthropic/claude-fable-5.2",
                "Anthropic: Claude Fable 5.2",
                "0.000015",
                true,
            ),
            ("tencent/hy4", "Tencent: Hy4", "0.0000001", true),
        ]);
        let script = vec![
            calls_reply(&[("c1", "models_pick", r#"{"task":"coding"}"#)]),
            ollama_models(&[]),
            text_reply("Picked."),
        ];
        let h = picking_harness(catalog, script, &arena).await;

        let got = results(&h.say("Which model for code?").await);
        let pick: Value = serde_json::from_str(&got[0].1).unwrap();
        assert_eq!(pick["board"], "text, style controlled");
        let options = &pick["options"];
        // Its 120 coding votes are too few: the overall's 1380.6 stands in, not 1450.
        assert_eq!(options[0]["model"]["model"], "tencent/hy4");
        assert_eq!(options[0]["score"], 1381.0);
        assert_eq!(options[0]["gap"], -140.0);
        assert_eq!(options[0]["from_overall"], true);
        assert_eq!(options[1]["model"]["model"], "anthropic/claude-fable-5.2");
        assert_eq!(options[1]["score"], 1520.0);
        assert_eq!(options[1].get("from_overall"), None);
        let note = pick["notes"][0].as_str().unwrap();
        assert!(note.starts_with("from_overall: the model has under 300 votes for coding"));
        let path = &arena.seen()[0].path;
        assert_eq!(path, "/text_style_control/latest-00000-of-00001.parquet");
    }

    #[tokio::test]
    async fn models_pick_says_when_the_leaderboard_cant_be_read_and_hiring_goes_on() {
        let arena = FakeEndpoint::start(vec![Reply::raw(503, b"busy".to_vec())]).await;
        let script = vec![
            calls_reply(&[("c1", "models_pick", PICK_AGENT)]),
            text_reply("Hiring as before."),
        ];
        let h = picking_harness(vendor_model_prices(), script, &arena).await;

        let got = results(&h.say("Which model for an agent?").await);
        assert_eq!(
            got[0].1,
            "LMArena's leaderboard is unavailable: HTTP 503. Hire as you would without it: \
             agents_overview lists your model, the tiers and pinned models."
        );
        assert!(got[0].2);
    }
}
