//! Stand-ins for `director-machine` that tests put behind a machine's link.

use director_machine::folders::Roots;
use director_machine::folders::SharedFolder;
use director_machine::protocol;
use director_machine::protocol::Answer;
use director_machine::protocol::FromMachine;
use director_machine::protocol::Offered;
use director_machine::protocol::Op;
use director_machine::protocol::Sent;
use director_machine::protocol::Shared;
use std::sync::Arc;

use super::Machines;

/// A test's CLI behind `Op::Harness` (`Machines::serve_fake_harness`): from its launch, the lines
/// written to its input (`None`: closed), and where its own lines go, the run, which ends when it
/// does, with how it exited: `End`'s error, `None` for exit 0.
#[cfg(test)]
pub type FakeCli = Arc<
    dyn Fn(
            director_machine::harness_runs::Launch,
            tokio::sync::mpsc::UnboundedReceiver<Option<String>>,
            tokio::sync::mpsc::UnboundedSender<String>,
        ) -> std::pin::Pin<Box<dyn Future<Output = Option<String>> + Send>>
        + Send
        + Sync,
>;

/// A test's answers for `Machines::serve_in_process`: an op's answer, or the op back for `serve`.
#[cfg(test)]
pub type StandIn = Arc<
    dyn Fn(Op) -> Result<std::pin::Pin<Box<dyn Future<Output = Answer> + Send>>, Op> + Send + Sync,
>;

impl Machines {
    /// Stands in for `director-machine` on machine `id` for a harness: each `Op::Harness` runs
    /// `cli` in process, as `harness_runs::serve_run` runs a CLI (`Started`, its lines, `End`),
    /// `HarnessWrite` reaches its input, and `Abort` drops it. Anything else is refused. Until
    /// the task is dropped.
    #[cfg(test)]
    pub async fn serve_fake_harness(&self, id: i64, cli: FakeCli) {
        use protocol::{Reply, Request, ToMachine};
        use tokio::sync::mpsc;

        let link = self.relay.open(id, None);
        // Large enough that answering a request never waits on the loop that drains it.
        let (out, mut sent) = mpsc::channel(1024);
        let mut inputs = std::collections::HashMap::new();
        let mut runs = std::collections::HashMap::new();
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                taken = link.next() => {
                    let Some(taken) = taken else { break };
                    for written in taken {
                        let reply = |call: u64, answer: Answer| {
                            Sent::Message(FromMachine::Reply(Reply { id: call, answer }))
                        };
                        match written {
                            ToMachine::Abort { id: call } => {
                                if let Some(run) = runs.remove(&call) {
                                    tokio::task::AbortHandle::abort(&run);
                                }
                            }
                            ToMachine::Request(Request {
                                id: call,
                                op: Op::Harness { launch, .. },
                            }) => {
                                let (input, lines_in) = mpsc::unbounded_channel();
                                inputs.insert(call, input);
                                let (lines, mut lines_out) = mpsc::unbounded_channel::<String>();
                                let run = cli(*launch, lines_in, lines);
                                let out = out.clone();
                                let task = tasks.spawn(async move {
                                    let started = FromMachine::Started { id: call };
                                    let _ = out.send(Sent::Message(started)).await;
                                    // Its lines end when it does, dropping their sender.
                                    let forward = async {
                                        while let Some(line) = lines_out.recv().await {
                                            let bytes = format!("{line}\n").into_bytes();
                                            let _ = out.send(Sent::Body { id: call, bytes }).await;
                                        }
                                    };
                                    let (error, ()) = tokio::join!(run, forward);
                                    let end = FromMachine::End { id: call, error };
                                    let _ = out.send(Sent::Message(end)).await;
                                });
                                runs.insert(call, task);
                            }
                            ToMachine::Request(Request {
                                id: call,
                                op: Op::HarnessWrite { harness, line },
                            }) => {
                                let written = inputs
                                    .get(&harness)
                                    .is_some_and(|input: &mpsc::UnboundedSender<_>| {
                                        input.send(line).is_ok()
                                    });
                                let _ = out.send(reply(call, Answer::Written(written))).await;
                            }
                            ToMachine::Request(Request { id: call, .. }) => {
                                let refused = Answer::Refused("a harness stand-in".to_owned());
                                let _ = out.send(reply(call, refused)).await;
                            }
                        }
                    }
                }
                Some(sent) = sent.recv() => {
                    self.relay.receive(id, sent).await;
                }
            }
        }
    }

    /// Stands in for `director-machine` on machine `id`: holds its link open, says what it shares
    /// as the program's hello does, answers its requests in process with `serve`, on this disk,
    /// from `shared`, and makes its model calls through `models` when it offers one, until the
    /// task is dropped. `answers` answers the ops it takes first, `serve` the ones it hands back:
    /// a test's MCP servers, which `serve` has none of. Each request is answered on a task of its
    /// own, as the program does.
    #[cfg(test)]
    pub async fn serve_in_process(
        &self,
        id: i64,
        shared: Shared,
        models: Option<(Arc<director_machine::models::ModelServer>, Offered)>,
        answers: Option<StandIn>,
    ) {
        use protocol::{Request, ToMachine};

        let shared = Arc::new(shared);
        let link = self
            .relay
            .open(id, models.as_ref().map(|(_, offered)| *offered));
        if let Ok(serving) = shared.serving()
            && let Roots::Under(roots) = &serving.roots
        {
            let shares = roots.iter().map(|root| SharedFolder::of(root)).collect();
            self.relay.set_shares(id, shares);
        }
        let (out, mut sent) = tokio::sync::mpsc::channel(16);
        let mut calls = std::collections::HashMap::new();
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                taken = link.next() => {
                    let Some(taken) = taken else { break };
                    for written in taken {
                        let out = out.clone();
                        match written {
                            ToMachine::Abort { id: call_id } => {
                                if let Some(call) = calls.remove(&call_id) {
                                    tokio::task::AbortHandle::abort(&call);
                                }
                            }
                            ToMachine::Request(Request {
                                id: call_id,
                                op: Op::Model { call },
                            }) if models.is_some() => {
                                let server = Arc::clone(&models.as_ref().expect("checked").0);
                                let task = tasks.spawn(async move {
                                    server.forward(call_id, call, &out).await;
                                });
                                calls.insert(call_id, task);
                            }
                            ToMachine::Request(request) => {
                                let shared = Arc::clone(&shared);
                                let answers = answers.clone();
                                tasks.spawn(async move {
                                    let op = match answers {
                                        Some(answers) => match answers(request.op) {
                                            Ok(answering) => {
                                                let reply = protocol::Reply {
                                                    id: request.id,
                                                    answer: answering.await,
                                                };
                                                let sent =
                                                    Sent::Message(FromMachine::Reply(reply));
                                                let _ = out.send(sent).await;
                                                return;
                                            }
                                            Err(op) => op,
                                        },
                                        None => request.op,
                                    };
                                    let answer = tokio::task::spawn_blocking(move || {
                                        protocol::serve(op, &shared)
                                    })
                                    .await
                                    .unwrap();
                                    let reply = protocol::Reply {
                                        id: request.id,
                                        answer,
                                    };
                                    let _ = out.send(Sent::Message(FromMachine::Reply(reply))).await;
                                });
                            }
                        }
                    }
                }
                Some(sent) = sent.recv() => {
                    self.relay.receive(id, sent).await;
                }
            }
        }
    }
}
