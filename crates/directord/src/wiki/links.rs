//! Links between a team's wiki pages (`plans/wiki-search-and-links.md`). `[[path]]` in a page,
//! or `[[path|label]]` to show the label, links to page `path`, which may not exist yet. Migration
//! 71's `wiki_links` keeps each live page's links by target path, so a page knows what links to
//! it; `write` replaces a page's links in its transaction. The web app's markdown parser reads
//! the same syntax (`markdown.ts`'s `wikiLinks`), with the same cases in its tests.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::{Connection, params};
use serde::Serialize;
use ts_rs::TS;

use super::{MANUAL, MANUAL_PAGES, check_path, list};

/// A link: its path holds no bracket, `|` or line break; its label no bracket or line break.
static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[\[([^\[\]\n|]+)(?:\|[^\[\]\n]*)?\]\]").expect("the link pattern is valid")
});

/// Most pages `wiki_read` names as linking to the one it reads.
pub const MAX_LINKED_FROM: usize = 20;

/// Each page of the manual and the pages it links to.
static MANUAL_LINKS: LazyLock<Vec<(&str, BTreeSet<String>)>> = LazyLock::new(|| {
    MANUAL_PAGES
        .iter()
        .map(|(path, text)| (*path, targets(text)))
        .collect()
});

/// The paths `text` links to, each once: those of its `[[path]]` and `[[path|label]]` outside
/// fenced code blocks and code spans, trimmed, that can name a page (`check_path`).
pub fn targets(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut fence: Option<(char, usize)> = None;
    for line in text.lines() {
        let start = line.trim_start_matches(' ');
        let opened = start
            .chars()
            .next()
            .filter(|c| *c == '`' || *c == '~')
            .map(|c| (c, start.chars().take_while(|x| *x == c).count()))
            .filter(|(_, n)| *n >= 3 && line.len() - start.len() <= 3)
            // A backtick fence's info string has no backtick: "```x```" is a code span.
            .filter(|(c, n)| fence.is_some() || *c == '~' || !start[*n..].contains('`'));
        match (fence, opened) {
            (None, Some(open)) => {
                fence = Some(open);
                continue;
            }
            (Some((c, n)), Some((d, m))) if c == d && m >= n && start.trim_end().len() == m => {
                fence = None;
                continue;
            }
            (Some(_), _) => continue,
            (None, None) => {}
        }
        for part in outside_code(line) {
            for link in LINK.captures_iter(part) {
                let path = link[1].trim();
                if check_path(path).is_ok() {
                    found.insert(path.to_owned());
                }
            }
        }
    }
    found
}

/// The pieces of `line` outside its code spans: a run of backticks opens one, which the next
/// run of as many closes. A run that nothing closes is text.
fn outside_code(line: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut from = 0;
    let mut at = 0;
    let bytes = line.as_bytes();
    while at < bytes.len() {
        if bytes[at] != b'`' {
            at += 1;
            continue;
        }
        let run = bytes[at..].iter().take_while(|b| **b == b'`').count();
        let after = at + run;
        let mut close = None;
        let mut look = after;
        while look < bytes.len() {
            if bytes[look] == b'`' {
                let other = bytes[look..].iter().take_while(|b| **b == b'`').count();
                if other == run {
                    close = Some(look + other);
                    break;
                }
                look += other;
            } else {
                look += 1;
            }
        }
        match close {
            Some(end) => {
                parts.push(&line[from..at]);
                from = end;
                at = end;
            }
            None => at = after,
        }
    }
    parts.push(&line[from..]);
    parts
}

/// Makes page `page`'s links those `text` holds (`None`: the page was deleted, so none), leaving
/// out a link to itself, `path`. In the caller's transaction, with the page's write.
pub fn keep(conn: &Connection, page: i64, path: &str, text: Option<&str>) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM wiki_links WHERE page_id = ?1", [page])?;
    let Some(text) = text else {
        return Ok(());
    };
    let mut insert =
        conn.prepare_cached("INSERT INTO wiki_links (page_id, target) VALUES (?1, ?2)")?;
    for target in targets(text) {
        if target != path {
            insert.execute(params![page, target])?;
        }
    }
    Ok(())
}

/// Migration 71's step: the links of every live page there is.
pub fn fill(conn: &Connection) -> rusqlite::Result<()> {
    let mut pages = conn.prepare("SELECT id, path, text FROM wiki_pages WHERE text IS NOT NULL")?;
    let mut rows = pages.query([])?;
    while let Some(row) = rows.next()? {
        keep(
            conn,
            row.get(0)?,
            row.get_ref(1)?.as_str()?,
            Some(row.get_ref(2)?.as_str()?),
        )?;
    }
    Ok(())
}

/// The pages of team `team`, and of the manual, that link to `path`, by path.
pub fn linked_from(conn: &Connection, team: i64, path: &str) -> rusqlite::Result<Vec<String>> {
    let mut from: Vec<String> = conn
        .prepare_cached(
            "SELECT p.path FROM wiki_links l JOIN wiki_pages p ON p.id = l.page_id
             WHERE l.target = ?2 AND p.team_id = ?1 AND p.text IS NOT NULL",
        )?
        .query_map(params![team, path], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    from.extend(
        MANUAL_LINKS
            .iter()
            .filter(|(at, links)| *at != path && links.contains(path))
            .map(|(at, _)| (*at).to_owned()),
    );
    from.sort();
    Ok(from)
}

/// Of `targets`, those that are neither a live page of team `team` nor one of the manual's.
pub fn missing(
    conn: &Connection,
    team: i64,
    targets: &BTreeSet<String>,
) -> rusqlite::Result<Vec<String>> {
    let mut exists = conn.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM wiki_pages
                        WHERE team_id = ?1 AND path = ?2 AND text IS NOT NULL)",
    )?;
    let mut missing = Vec::new();
    for target in targets {
        let manual = target.starts_with(MANUAL) && MANUAL_PAGES.iter().any(|(p, _)| p == target);
        if !manual && !exists.query_row(params![team, target], |row| row.get::<_, bool>(0))? {
            missing.push(target.clone());
        }
    }
    Ok(missing)
}

/// What a write's result adds about the links of `text` that lead nowhere in team `team`; empty
/// when they all lead somewhere.
pub fn missing_note(
    conn: &Connection,
    team: i64,
    path: &str,
    text: &str,
) -> rusqlite::Result<String> {
    let mut links = targets(text);
    links.remove(path);
    let missing = missing(conn, team, &links)?;
    Ok(match missing.as_slice() {
        [] => String::new(),
        [one] => format!("; it links to {one}, which doesn't exist"),
        many => format!("; it links to {}, which don't exist", many.join(", ")),
    })
}

/// A page in the graph of a team's wiki.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct WikiNode {
    pub path: String,
    /// Its length, in characters; 0 for a missing page.
    pub chars: i64,
    /// No page has the path: only links lead to it.
    pub missing: bool,
}

/// A link in the graph of a team's wiki.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct WikiEdge {
    pub from: String,
    pub to: String,
}

#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct WikiGraph {
    /// Every live page of the team and the manual, by path, then the missing pages links lead
    /// to.
    pub nodes: Vec<WikiNode>,
    pub links: Vec<WikiEdge>,
}

/// Team `team`'s wiki as a graph: its live pages and the manual's, every link between them, and
/// the pages links lead to that don't exist.
pub fn graph(conn: &Connection, team: i64) -> rusqlite::Result<WikiGraph> {
    let mut nodes: Vec<WikiNode> = list(conn, team, "")?
        .into_iter()
        .map(|(path, chars, ..)| WikiNode {
            path,
            chars,
            missing: false,
        })
        .collect();
    let mut links: Vec<WikiEdge> = conn
        .prepare_cached(
            "SELECT p.path, l.target FROM wiki_links l JOIN wiki_pages p ON p.id = l.page_id
             WHERE p.team_id = ?1 AND p.text IS NOT NULL",
        )?
        .query_map([team], |row| {
            Ok(WikiEdge {
                from: row.get(0)?,
                to: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (from, targets) in MANUAL_LINKS.iter() {
        links.extend(targets.iter().filter(|to| to != from).map(|to| WikiEdge {
            from: (*from).to_owned(),
            to: to.clone(),
        }));
    }
    links.sort_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
    let pages: BTreeSet<&str> = nodes.iter().map(|node| node.path.as_str()).collect();
    let missing: BTreeSet<String> = links
        .iter()
        .filter(|link| !pages.contains(link.to.as_str()))
        .map(|link| link.to.clone())
        .collect();
    nodes.extend(missing.into_iter().map(|path| WikiNode {
        path,
        chars: 0,
        missing: true,
    }));
    Ok(WikiGraph { nodes, links })
}

/// The line `wiki_read` ends a page with: the pages that link to it, at most `MAX_LINKED_FROM`;
/// empty when none does.
pub fn linked_from_line(from: &[String]) -> String {
    match from.len() {
        0 => String::new(),
        n if n <= MAX_LINKED_FROM => format!("[linked from: {}]\n", from.join(", ")),
        n => format!(
            "[linked from: {} and {} more]\n",
            from[..MAX_LINKED_FROM].join(", "),
            n - MAX_LINKED_FROM
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::sessions::tests::{insert_user, owner};
    use crate::storage::Limits;
    use crate::wiki::{Author, WikiCall, purge, run, write};

    /// Ann's team, with her chat 7 for an agent's calls.
    fn team(conn: &Connection) -> (i64, Author) {
        let ann = insert_user(conn, "ann@example.com");
        let team = owner(conn, ann).team.id;
        conn.execute(
            "INSERT INTO chat_sessions (id, user_id, team_id, title, model)
             VALUES (7, ?1, ?2, 'a', 'm')",
            params![ann.0, team],
        )
        .unwrap();
        (team, Author::Person(ann))
    }

    fn put(conn: &Connection, team: i64, by: Author, path: &str, text: Option<&str>) {
        write(conn, Limits::DEFAULT, team, path, text, by, None)
            .unwrap()
            .unwrap();
    }

    /// The cases the web app's parser has too (`test/markdown.test.mjs`).
    #[test]
    fn a_link_is_a_path_in_double_brackets_outside_code() {
        let text = "See [[how/release]] and [[ops/keys|the keys]], twice: [[how/release]].\n\
                    Not `[[in/code]]`, nor ``a ` [[in/double]]``, nor [[Bad Path]] or [[]].\n\
                    [[a|b|c]], [[ spaced/path ]] and [[x/y]]trailing; ```inline [[in/span]]```\n\
                    ```rust\n[[in/fence]]\n```\n\
                    ~~~~\n[[in/tilde]]\n~~~\n~~~~\n\
                    `unclosed [[after/tick]]\n\
                    ```x``` [[after/span]]";
        assert_eq!(
            targets(text).into_iter().collect::<Vec<_>>(),
            [
                "a",
                "after/span",
                "after/tick",
                "how/release",
                "ops/keys",
                "spaced/path",
                "x/y"
            ]
        );
    }

    #[test]
    fn a_page_knows_what_links_to_it_and_which_of_its_links_lead_nowhere() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let (team, ann) = team(conn);
            put(
                conn,
                team,
                ann,
                "index",
                Some("[[how/release]], [[ops/rollback]], [[index]]"),
            );
            put(
                conn,
                team,
                ann,
                "how/release",
                Some("Back to [[index]]; see [[director/wiki]]."),
            );
            let other: i64 = conn.query_row(
                "INSERT INTO teams (org_id, name) SELECT org_id, 'other' FROM teams WHERE id = ?1
                 RETURNING id",
                [team],
                |row| row.get(0),
            )?;
            put(conn, other, ann, "theirs", Some("[[how/release]]"));

            assert_eq!(linked_from(conn, team, "how/release")?, ["index"]);
            assert_eq!(linked_from(conn, team, "ops/rollback")?, ["index"]);
            assert_eq!(linked_from(conn, team, "index")?, ["how/release"]);
            assert!(linked_from(conn, team, "director/wiki")?.contains(&"how/release".to_owned()));
            assert_eq!(
                missing(
                    conn,
                    team,
                    &targets("[[how/release]] [[ops/rollback]] [[director/wiki]]")
                )?,
                ["ops/rollback"]
            );

            put(conn, team, ann, "how/release", None);
            assert_eq!(linked_from(conn, team, "index")?, Vec::<String>::new());
            assert_eq!(
                missing(conn, team, &targets("[[how/release]]"))?,
                ["how/release"]
            );
            assert_eq!(purge(conn, team, "index", 1)?, Some(Ok(())));
            assert_eq!(
                linked_from(conn, team, "ops/rollback")?,
                Vec::<String>::new()
            );
            let left: i64 =
                conn.query_row("SELECT count(*) FROM wiki_links", [], |row| row.get(0))?;
            assert_eq!(left, 1, "theirs, in the other team");
            Ok(())
        })
        .unwrap();
    }

    /// `wiki_read` ends a page with what links to it; a write names its links that lead nowhere.
    #[test]
    fn the_tools_say_what_links_where() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let (team, _) = team(conn);
            let call = |call: WikiCall| run(conn, Limits::DEFAULT, team, 7, &call).unwrap().output;
            assert_eq!(
                call(WikiCall::Write {
                    path: "index".to_owned(),
                    content: "[[how/release]] and [[ops/rollback]]".to_owned(),
                }),
                "wrote index: revision 1; it links to how/release, ops/rollback, which don't exist"
            );
            assert_eq!(
                call(WikiCall::Write {
                    path: "how/release".to_owned(),
                    content: "Run it.\n[[index]]".to_owned(),
                }),
                "wrote how/release: revision 1"
            );
            assert_eq!(
                call(WikiCall::Edit {
                    path: "how/release".to_owned(),
                    old_text: "Run it.".to_owned(),
                    new_text: "Run [[ops/check]].".to_owned(),
                    replace_all: false,
                }),
                "edited how/release: replaced 1 occurrence, at line 1; revision 2; it links to \
                 ops/check, which doesn't exist"
            );
            assert_eq!(
                call(WikiCall::Read {
                    path: "how/release".to_owned(),
                    offset: 1,
                    limit: 10,
                }),
                "     1\tRun [[ops/check]].\n     2\t[[index]]\n[linked from: index]\n"
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn the_graph_holds_every_page_every_link_and_the_pages_links_lead_to() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let (team, ann) = team(conn);
            put(
                conn,
                team,
                ann,
                "index",
                Some("[[how/release]] [[ops/rollback]]"),
            );
            put(
                conn,
                team,
                ann,
                "how/release",
                Some("[[index]] [[director/wiki]]"),
            );
            put(conn, team, ann, "gone", Some("[[index]]"));
            put(conn, team, ann, "gone", None);
            let graph = graph(conn, team)?;
            let node = |path: &str| graph.nodes.iter().find(|node| node.path == path);
            assert_eq!(
                node("index").map(|n| (n.chars, n.missing)),
                Some((32, false))
            );
            assert_eq!(node("ops/rollback").map(|n| n.missing), Some(true));
            assert!(node("director/wiki").is_some_and(|n| !n.missing));
            assert_eq!(node("gone"), None);
            let edge = |from: &str, to: &str| WikiEdge {
                from: from.to_owned(),
                to: to.to_owned(),
            };
            let team_links: Vec<&WikiEdge> = graph
                .links
                .iter()
                .filter(|link| !link.from.starts_with(MANUAL))
                .collect();
            assert_eq!(
                team_links,
                [
                    &edge("how/release", "director/wiki"),
                    &edge("how/release", "index"),
                    &edge("index", "how/release"),
                    &edge("index", "ops/rollback"),
                ]
            );
            assert!(graph.links.iter().any(|link| link.from.starts_with(MANUAL)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn wiki_read_names_at_most_twenty_pages_linking_in() {
        let from: Vec<String> = (1..=22).map(|n| format!("p{n:02}")).collect();
        assert_eq!(linked_from_line(&[]), "");
        assert_eq!(linked_from_line(&from[..2]), "[linked from: p01, p02]\n");
        let line = linked_from_line(&from);
        assert!(line.ends_with(", p20 and 2 more]\n"), "{line}");
    }
}
