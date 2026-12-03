//! A chat's folders, on the computer that holds them: checking them, making one for a hire,
//! and reading their instruction files and a manager's notes.

use director_machine::context::LoadedContext;
use director_machine::protocol::{Answer, Op};

use crate::auth::UserId;
use crate::chat::Chat;
use crate::chat::error::SessionError;
use crate::context;
use crate::machines::{self, OnMachine};
use crate::teams;

impl Chat {
    /// Where `raw` should be stored, as `machine` (`None`: this computer) resolves them
    /// (`Op::CheckFolders`). No folders need no machine, even an offline one; this computer's
    /// are only for those it serves (`Machines::this_computer_refusal`).
    pub(in crate::chat) async fn check_folders(
        &self,
        user: UserId,
        machine: Option<&OnMachine>,
        raw: Vec<String>,
    ) -> Result<Vec<String>, SessionError> {
        if raw.is_empty() {
            return Ok(raw);
        }
        if machine.is_none()
            && let Some(why) = self.env.machines.this_computer_refusal(user).await?
        {
            return Err(SessionError::Invalid(why.to_owned()));
        }
        let asked = raw.len();
        let op = Op::CheckFolders { folders: raw };
        let answer = self
            .env
            .machines
            .ask(
                machine.map(|machine| machine.id),
                op,
                machines::FOLDER_TIMEOUT,
            )
            .await;
        match answer {
            Ok(Answer::Checked(Ok(folders))) if folders.len() == asked => Ok(folders),
            Ok(Answer::Checked(Err(why))) => Err(SessionError::Invalid(why)),
            Ok(_) => Err(SessionError::Machine(
                "the machine's answer isn't a check of those folders".to_owned(),
            )),
            Err(err) => {
                let name = machine.map_or("this computer", |machine| &machine.name);
                Err(SessionError::Machine(machines::unavailable(name, &err)))
            }
        }
    }

    /// Makes `folder` on `machine` (`None`: this computer) for a hire (`Op::MakeFolder`): the new
    /// folder as the machine resolves it, or why not, as a message for the model. This
    /// computer's disk is only for those it serves (`Machines::this_computer_refusal`).
    pub(in crate::chat) async fn make_folder(
        &self,
        user: UserId,
        machine: Option<&OnMachine>,
        folder: machines::NewFolder,
    ) -> rusqlite::Result<Result<String, String>> {
        if machine.is_none()
            && let Some(why) = self.env.machines.this_computer_refusal(user).await?
        {
            return Ok(Err(why.to_owned()));
        }
        let op = Op::MakeFolder {
            parent: folder.parent,
            name: folder.name,
        };
        let name = machine.map_or("this computer", |machine| &machine.name);
        let answer = self
            .env
            .machines
            .ask(machine.map(|m| m.id), op, machines::FOLDER_TIMEOUT)
            .await;
        Ok(match answer {
            Ok(Answer::Made(Ok(path))) => Ok(path),
            Ok(Answer::Made(Err(why)))
                if why.ends_with(director_machine::folders::ALREADY_EXISTS) =>
            {
                Err(format!("{why}; give it in folders instead"))
            }
            Ok(Answer::Made(Err(why)) | Answer::Refused(why)) => Err(why),
            Ok(Answer::NeedsUnlock) => Err(machines::NOT_RUN_LOCKED.to_owned()),
            Ok(_) => Err(format!("{name}'s answer isn't a new folder")),
            Err(err) => Err(machines::unanswered_tool(name, &err, true)),
        })
    }

    /// `folders`' instruction files, skills and agent types, as the computer holding them reads
    /// them (`Op::LoadContext`), and the path of scratch folder `scratch` (`Settings::scratch`)
    /// as it makes it, or why they can't be read. `this_computer`: whether the session's account
    /// may use this computer's disk (`Settings::this_computer`).
    pub(super) async fn load_folders(
        &self,
        machine: Option<&OnMachine>,
        (folders, scratch): (&[String], Option<&str>),
        this_computer: bool,
    ) -> Result<LoadedContext, String> {
        let name = machine.map_or("this computer", |machine| &machine.name);
        if machine.is_none() && !this_computer {
            return Err(teams::NOT_THE_OPERATOR.to_owned());
        }
        let op = Op::LoadContext {
            folders: folders.to_vec(),
            scratch: scratch.map(str::to_owned),
        };
        let answer = self
            .env
            .machines
            .ask(
                machine.map(|machine| machine.id),
                op,
                machines::FOLDER_TIMEOUT,
            )
            .await;
        match answer {
            Ok(Answer::Context(Ok(loaded))) => Ok(loaded),
            Ok(Answer::Context(Err(why)) | Answer::Refused(why)) => Err(format!("{name}: {why}")),
            Ok(Answer::NeedsUnlock) => Err(format!("{name} is locked")),
            Ok(_) => Err(format!("{name} answered something else")),
            Err(err) => Err(machines::unavailable(name, &err)),
        }
    }

    /// A manager's notes, `context::MANAGER_NOTES` in the first of `folders`, as the computer
    /// holding them reads them (`Op::ReadText`, which every machine has), or why they can't be
    /// read: none written yet among the reasons. `this_computer` as for `load_folders`.
    pub(super) async fn read_manager_notes(
        &self,
        machine: Option<&OnMachine>,
        folders: &[String],
        this_computer: bool,
    ) -> Result<String, String> {
        let name = machine.map_or("this computer", |machine| &machine.name);
        if machine.is_none() && !this_computer {
            return Err(teams::NOT_THE_OPERATOR.to_owned());
        }
        let op = Op::ReadText {
            folders: folders.to_vec(),
            path: context::MANAGER_NOTES.to_owned(),
        };
        let answer = self
            .env
            .machines
            .ask(
                machine.map(|machine| machine.id),
                op,
                machines::FOLDER_TIMEOUT,
            )
            .await;
        match answer {
            Ok(Answer::Ran(read)) if !read.is_error => Ok(read.output),
            Ok(Answer::Ran(read)) => Err(read.output),
            Ok(Answer::Refused(why)) => Err(why),
            Ok(Answer::NeedsUnlock) => Err(format!("{name} is locked")),
            Ok(_) => Err(format!("{name} answered something else")),
            Err(err) => Err(machines::unavailable(name, &err)),
        }
    }
}
