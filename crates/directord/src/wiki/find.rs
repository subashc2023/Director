//! Ranked search of a team's wiki by words (`plans/wiki-search-and-links.md`): `wiki_find` and
//! the web app's search. Migration 70's FTS5 index `wiki_fts` holds every team's live pages,
//! porter stemmed, so "deploying" finds "deploy". A query names its team as a column, so FTS5
//! reads only that team's hits, and joins the pages on the team as well. The manual's pages are
//! built in, not rows, so they have an index of their own, in memory, made the same way.

use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use rusqlite::{Connection, params};
use serde::Serialize;
use ts_rs::TS;

use super::{MANUAL, MANUAL_PAGES};

/// How `wiki_fts` splits text into words, as migration 70 made it.
const TOKENIZE: &str = "porter unicode61 remove_diacritics 2";
/// Most of the team's pages `find` returns.
pub const MAX_HITS: usize = 20;
/// Fewest letters and digits the last word needs to also match as the start of a word.
const PREFIX_FROM: usize = 3;
/// Most words a snippet shows.
const SNIPPET_WORDS: i64 = 16;
/// Where SQLite's snippet marks a match: private-use characters, read into `SnippetPart`s.
const OPEN: char = '\u{E000}';
const CLOSE: char = '\u{E001}';
/// The team the manual's index files its pages under.
const MANUAL_TEAM: i64 = 0;
/// How much shorter than a misspelled word's stem a term compared with its start may be
/// ("configuraton" has no suffix porter knows, so it stays whole; "configuration" is "configur").
const STEM_CUT: usize = 5;
/// The shortest term compared with the start of a word.
const SHORTEST_CUT: usize = 5;
/// Most close words tried for one that isn't found, best first.
const CLOSE_TRIED: usize = 5;

/// A word or a phrase of a query.
#[derive(Debug, Clone, PartialEq)]
pub struct Term {
    pub text: String,
    /// Given in double quotes: its words match only together, in order.
    pub phrase: bool,
    /// A word as the index keeps it (`closest`), which matches as the start of a word: porter
    /// would cut it again ("releas" is "relea").
    pub stem: bool,
}

/// `query`'s terms: each phrase in double quotes (an unclosed one runs to the end), and each
/// word outside them. A term with no letter or digit is left out, as FTS5 would match nothing for
/// it.
pub fn terms(query: &str) -> Vec<Term> {
    let mut terms = Vec::new();
    for (n, part) in query.split('"').enumerate() {
        if n % 2 == 1 {
            terms.push(Term {
                text: part.trim().to_owned(),
                phrase: true,
                stem: false,
            });
        } else {
            terms.extend(part.split_whitespace().map(|word| Term {
                text: word.to_owned(),
                phrase: false,
                stem: false,
            }));
        }
    }
    terms.retain(|term| term.text.chars().any(char::is_alphanumeric));
    terms
}

/// Term `n` of `terms` in FTS5's query syntax: quoted, so an operator, a column filter or a `*`
/// in it is only text. The last, a word of `PREFIX_FROM` letters or more, also matches as the
/// start of a word, for search as you type; so does a stem.
fn quoted(terms: &[Term], n: usize) -> String {
    let term = &terms[n];
    let text = format!("\"{}\"", term.text.replace('"', "\"\""));
    let letters = term.text.chars().filter(|c| c.is_alphanumeric()).count();
    if term.stem || (n + 1 == terms.len() && !term.phrase && letters >= PREFIX_FROM) {
        format!("{text}*")
    } else {
        text
    }
}

/// The FTS5 query for `inner`, a query in its syntax, in team `team`'s pages: the index files a
/// page's team as `t` and its id (migration 70).
fn in_team(team: i64, inner: &str) -> String {
    format!("team : \"t{team}\" AND ({inner})")
}

/// A piece of a snippet.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct SnippetPart {
    pub text: String,
    /// It matched a word of the query.
    pub marked: bool,
}

/// A page `find` found.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct WikiHit {
    pub path: String,
    pub revision: i64,
    /// Empty for a page of the manual.
    pub updated_at: String,
    /// Text around its best match, the words that matched marked.
    pub snippet: Vec<SnippetPart>,
}

#[derive(Debug, Default, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct WikiFound {
    /// The team's pages, best first, then the manual's.
    pub hits: Vec<WikiHit>,
    /// The words of the query no page has, when `hits` are for the closest words the wiki has
    /// instead.
    pub close_to: Vec<String>,
}

/// The manual's own index, `wiki_fts` and `wiki_terms` as migration 70 makes them, its pages
/// filed under `MANUAL_TEAM`; and `stems`, where a word is split as the index splits it (`stem`).
static MANUAL_INDEX: LazyLock<Mutex<Connection>> = LazyLock::new(|| {
    let conn = Connection::open_in_memory().expect("SQLite opens a database in memory");
    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE wiki_fts USING fts5(team, path, text, tokenize = '{TOKENIZE}');
         CREATE VIRTUAL TABLE wiki_terms USING fts5vocab(wiki_fts, 'row');
         CREATE VIRTUAL TABLE stems USING fts5(word, tokenize = '{TOKENIZE}');
         CREATE VIRTUAL TABLE stem_terms USING fts5vocab(stems, 'row');"
    ))
    .expect("the manual's index is made");
    for (path, text) in MANUAL_PAGES {
        conn.execute(
            "INSERT INTO wiki_fts (team, path, text) VALUES (?1, ?2, ?3)",
            params![format!("t{MANUAL_TEAM}"), path, text],
        )
        .expect("a manual page is indexed");
    }
    Mutex::new(conn)
});

/// The manual's index. Only `stem` writes to it after it is made, and it empties `stems` first,
/// so a panic while it was held left nothing that matters.
fn manual() -> MutexGuard<'static, Connection> {
    MANUAL_INDEX.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `word` as the index keeps it, lowercase and porter stemmed ("depoly" is "depoli"), split by
/// the same tokenizer in the manual's `stems`; `None` when it is more than one word, such as
/// "upgrade.sh".
fn stem(manual: &Connection, word: &str) -> rusqlite::Result<Option<String>> {
    manual.execute("DELETE FROM stems", [])?;
    manual.execute("INSERT INTO stems (word) VALUES (?1)", [word])?;
    let terms: Vec<String> = manual
        .prepare_cached("SELECT term FROM stem_terms")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    manual.execute("DELETE FROM stems", [])?;
    Ok(match <[String; 1]>::try_from(terms) {
        Ok([one]) => Some(one),
        Err(_) => None,
    })
}

/// Team `team`'s pages under `prefix` that hold every term of `terms`, best first (a match in
/// the path counts five times one in the text), at most `MAX_HITS`, then the manual's. When that
/// is none, each word no page has gives way to the closest word the wiki has, if it then finds
/// some.
pub fn find(
    conn: &Connection,
    team: i64,
    terms: &[Term],
    prefix: &str,
) -> rusqlite::Result<WikiFound> {
    let manual = manual();
    let hits = search(conn, &manual, team, terms, prefix)?;
    if !hits.is_empty() || terms.is_empty() {
        return Ok(WikiFound {
            hits,
            close_to: Vec::new(),
        });
    }
    let mut close = terms.to_vec();
    let mut close_to = Vec::new();
    for (n, term) in terms.iter().enumerate() {
        if term.phrase || known(conn, &manual, team, &quoted(terms, n))? {
            continue;
        }
        let Some(word) = closest(conn, &manual, team, &term.text)? else {
            return Ok(WikiFound::default());
        };
        close[n] = Term {
            text: word,
            phrase: false,
            stem: true,
        };
        close_to.push(term.text.clone());
    }
    if close_to.is_empty() {
        return Ok(WikiFound::default());
    }
    let hits = search(conn, &manual, team, &close, prefix)?;
    Ok(match hits.is_empty() {
        true => WikiFound::default(),
        false => WikiFound { hits, close_to },
    })
}

/// `find`'s hits for `terms` as they are: the team's, then the manual's.
fn search(
    conn: &Connection,
    manual: &Connection,
    team: i64,
    terms: &[Term],
    prefix: &str,
) -> rusqlite::Result<Vec<WikiHit>> {
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let inner = (0..terms.len())
        .map(|n| quoted(terms, n))
        .collect::<Vec<_>>()
        .join(" AND ");
    let snippet = |row: &rusqlite::Row| -> rusqlite::Result<WikiHit> {
        Ok(WikiHit {
            path: row.get(0)?,
            revision: row.get(1)?,
            updated_at: row.get(2)?,
            snippet: parts(&row.get::<_, String>(3)?),
        })
    };
    let (open, close) = (OPEN.to_string(), CLOSE.to_string());
    let mut hits = conn
        .prepare_cached(
            "SELECT p.path, p.revision, p.updated_at, snippet(wiki_fts, 2, ?4, ?5, '…', ?6)
             FROM wiki_fts JOIN wiki_pages p ON p.id = wiki_fts.rowid
             WHERE wiki_fts MATCH ?1 AND p.team_id = ?2 AND substr(p.path, 1, length(?3)) = ?3
             ORDER BY bm25(wiki_fts, 0.0, 5.0, 1.0) LIMIT ?7",
        )?
        .query_map(
            params![
                in_team(team, &inner),
                team,
                prefix,
                open,
                close,
                SNIPPET_WORDS,
                MAX_HITS as i64
            ],
            snippet,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if MANUAL.starts_with(prefix) || prefix.starts_with(MANUAL) {
        let pages = manual
            .prepare_cached(
                "SELECT path, 1, '', snippet(wiki_fts, 2, ?3, ?4, '…', ?5) FROM wiki_fts
                 WHERE wiki_fts MATCH ?1 AND substr(path, 1, length(?2)) = ?2
                 ORDER BY bm25(wiki_fts, 0.0, 5.0, 1.0)",
            )?
            .query_map(
                params![
                    in_team(MANUAL_TEAM, &inner),
                    prefix,
                    open,
                    close,
                    SNIPPET_WORDS
                ],
                snippet,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        hits.extend(pages);
    }
    Ok(hits)
}

/// Whether some page of team `team`, or of the manual, matches `inner`, a query in FTS5's
/// syntax.
fn known(conn: &Connection, manual: &Connection, team: i64, inner: &str) -> rusqlite::Result<bool> {
    let in_wiki: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM wiki_fts JOIN wiki_pages p ON p.id = wiki_fts.rowid
                        WHERE wiki_fts MATCH ?1 AND p.team_id = ?2)",
        params![in_team(team, inner), team],
        |row| row.get(0),
    )?;
    if in_wiki {
        return Ok(true);
    }
    manual.query_row(
        "SELECT EXISTS (SELECT 1 FROM wiki_fts WHERE wiki_fts MATCH ?1)",
        [in_team(MANUAL_TEAM, inner)],
        |row| row.get(0),
    )
}

/// The term closest to `word` that team `team`'s pages or the manual's have, within an edit
/// distance of 1 up to 5 letters and 2 beyond, compared as the index keeps both: stemmed. A
/// misspelled suffix stops porter, so a term of `SHORTEST_CUT` letters or more is also compared
/// with the stem's start as long as it, a step further off. Candidates come from the index's
/// vocabulary, every team's, so each is tried in the team before it is taken: a word only
/// another team has is never used. Best first: the nearest, then the longest, then the one in
/// more pages.
fn closest(
    conn: &Connection,
    manual: &Connection,
    team: i64,
    word: &str,
) -> rusqlite::Result<Option<String>> {
    let Some(stem) = stem(manual, word)? else {
        return Ok(None);
    };
    let stem: Vec<char> = stem.chars().collect();
    let most = if word.chars().count() <= 5 { 1 } else { 2 };
    let shortest = stem.len().saturating_sub(STEM_CUT).max(1) as i64;
    let longest = (stem.len() + most) as i64;
    let mut near: Vec<(usize, String, i64)> = Vec::new();
    for vocabulary in [conn, manual] {
        let mut terms = vocabulary.prepare_cached(
            "SELECT term, doc FROM wiki_terms WHERE length(term) BETWEEN ?1 AND ?2",
        )?;
        let mut rows = terms.query(params![shortest, longest])?;
        while let Some(row) = rows.next()? {
            let term: String = row.get(0)?;
            let chars: Vec<char> = term.chars().collect();
            let mut apart = distance(&chars, &stem);
            if chars.len() >= SHORTEST_CUT.max(stem.len() * 2 / 3) && chars.len() < stem.len() {
                apart = apart.min(distance(&chars, &stem[..chars.len()]) + 1);
            }
            if apart <= most {
                near.push((apart, term, row.get(1)?));
            }
        }
    }
    near.sort_by(|a, b| {
        (
            a.0,
            std::cmp::Reverse(a.1.chars().count()),
            std::cmp::Reverse(a.2),
        )
            .cmp(&(
                b.0,
                std::cmp::Reverse(b.1.chars().count()),
                std::cmp::Reverse(b.2),
            ))
    });
    near.dedup_by(|a, b| a.1 == b.1);
    for (_, term, _) in near.into_iter().take(CLOSE_TRIED) {
        let quoted = format!("\"{}\"*", term.replace('"', "\"\""));
        if known(conn, manual, team, &quoted)? {
            return Ok(Some(term));
        }
    }
    Ok(None)
}

/// The edit distance between `a` and `b`, a swap of two letters side by side counting as one
/// edit (optimal string alignment).
fn distance(a: &[char], b: &[char]) -> usize {
    let mut rows = vec![(0..=b.len()).collect::<Vec<usize>>()];
    for (i, &x) in a.iter().enumerate() {
        let mut row = vec![i + 1; b.len() + 1];
        for (j, &y) in b.iter().enumerate() {
            let above = &rows[i];
            let mut best = (above[j + 1] + 1)
                .min(row[j] + 1)
                .min(above[j] + usize::from(x != y));
            if i > 0 && j > 0 && x == b[j - 1] && a[i - 1] == y {
                best = best.min(rows[i - 1][j - 1] + 1);
            }
            row[j + 1] = best;
        }
        rows.push(row);
    }
    rows[a.len()][b.len()]
}

/// SQLite's snippet, each run of whitespace one space, in pieces at its marks.
fn parts(snippet: &str) -> Vec<SnippetPart> {
    let mut parts: Vec<SnippetPart> = Vec::new();
    let mut marked = false;
    let mut after_space = true;
    for c in snippet.chars() {
        let c = match c {
            OPEN | CLOSE => {
                marked = c == OPEN;
                continue;
            }
            c if c.is_whitespace() && after_space => continue,
            c if c.is_whitespace() => ' ',
            c => c,
        };
        after_space = c == ' ';
        match parts.last_mut() {
            Some(part) if part.marked == marked => part.text.push(c),
            _ => parts.push(SnippetPart {
                text: c.to_string(),
                marked,
            }),
        }
    }
    if let Some(part) = parts.last_mut()
        && part.text.ends_with(' ')
    {
        part.text.pop();
        if part.text.is_empty() {
            parts.pop();
        }
    }
    parts
}

/// `found` as `wiki_find` gives it to the model: each page's path and revision, then its
/// snippet, the words that matched in bold.
pub fn text(found: &WikiFound) -> String {
    if found.hits.is_empty() {
        return "No page matches.".to_owned();
    }
    let mut lines = Vec::new();
    for hit in &found.hits {
        lines.push(match hit.path.starts_with(MANUAL) {
            true => format!("{} (Director's manual)", hit.path),
            false => format!(
                "{} (revision {}, {})",
                hit.path, hit.revision, hit.updated_at
            ),
        });
        let snippet: String = hit
            .snippet
            .iter()
            .map(|part| match part.marked {
                true => format!("**{}**", part.text),
                false => part.text.clone(),
            })
            .collect();
        lines.push(format!("  {snippet}"));
    }
    if !found.close_to.is_empty() {
        let words: Vec<String> = found.close_to.iter().map(|w| format!("\"{w}\"")).collect();
        lines.push(format!(
            "[no page has {}: these are for the closest words the wiki has]",
            words.join(" or ")
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::sessions::tests::{insert_user, owner};
    use crate::storage::Limits;
    use crate::wiki::{Author, write};

    /// Ann's team and Bob's, each with pages `(path, text)`.
    fn teams(conn: &Connection, ann: &[(&str, &str)], bob: &[(&str, &str)]) -> (i64, i64) {
        let mut ids = Vec::new();
        for (email, pages) in [("ann@example.com", ann), ("bob@example.com", bob)] {
            let user = insert_user(conn, email);
            let team = owner(conn, user).team.id;
            for (path, text) in pages {
                write(
                    conn,
                    Limits::DEFAULT,
                    team,
                    path,
                    Some(text),
                    Author::Person(user),
                    None,
                )
                .unwrap()
                .unwrap();
            }
            ids.push(team);
        }
        (ids[0], ids[1])
    }

    /// The paths `query` finds in team `team`, under `prefix`, the manual's included.
    fn all_paths(conn: &Connection, team: i64, query: &str, prefix: &str) -> Vec<String> {
        find(conn, team, &terms(query), prefix)
            .unwrap()
            .hits
            .into_iter()
            .map(|hit| hit.path)
            .collect()
    }

    /// The team's pages `query` finds in team `team`, under `prefix`.
    fn paths(conn: &Connection, team: i64, query: &str, prefix: &str) -> Vec<String> {
        let mut paths = all_paths(conn, team, query, prefix);
        paths.retain(|path| !path.starts_with(MANUAL));
        paths
    }

    #[test]
    fn a_query_is_words_and_phrases_never_fts5_syntax() {
        let words = |query: &str| -> Vec<(String, bool)> {
            terms(query)
                .into_iter()
                .map(|t| (t.text, t.phrase))
                .collect()
        };
        assert_eq!(
            words(r#"release "roll back" - OR team_id:2 x*"#),
            [
                ("release".to_owned(), false),
                ("roll back".to_owned(), true),
                ("OR".to_owned(), false),
                ("team_id:2".to_owned(), false),
                ("x*".to_owned(), false),
            ]
        );
        assert_eq!(
            words(r#"a "unclosed phrase"#)[1],
            ("unclosed phrase".to_owned(), true)
        );
        assert!(words(" - ... \"\" ").is_empty());
        let all = terms(r#"say "hi" there"#);
        assert_eq!(quoted(&all, 0), r#""say""#);
        assert_eq!(quoted(&all, 1), r#""hi""#);
        assert_eq!(quoted(&all, 2), r#""there"*"#);
        assert_eq!(quoted(&terms("go"), 0), r#""go""#);
    }

    #[test]
    fn pages_are_ranked_by_where_and_how_their_words_match() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let (ann, _) = teams(
                conn,
                &[
                    ("notes/misc", "Once we talked about a release in passing."),
                    (
                        "how/release",
                        "Deploying: run upgrade.sh, which snapshots the database.",
                    ),
                    ("ops/keys", "The deploy key lives in the vault."),
                ],
                &[],
            );
            // The page named for it first.
            assert_eq!(
                paths(conn, ann, "release", ""),
                ["how/release", "notes/misc"]
            );
            // Word forms, and the last word as the start of one, in either order: each page
            // has the word once.
            for query in ["deployed", "deplo"] {
                let mut found = paths(conn, ann, query, "");
                found.sort();
                assert_eq!(found, ["how/release", "ops/keys"], "{query}");
            }
            assert_eq!(paths(conn, ann, "deploy vault", ""), ["ops/keys"]);
            assert_eq!(paths(conn, ann, "deploy", "ops/"), ["ops/keys"]);
            // A phrase matches only in order.
            assert_eq!(
                paths(conn, ann, r#""key deploy""#, ""),
                Vec::<String>::new()
            );
            assert_eq!(paths(conn, ann, r#""deploy key""#, ""), ["ops/keys"]);

            let found = find(conn, ann, &terms("snapshot"), "")?;
            let hit = &found.hits[0];
            assert_eq!((hit.path.as_str(), hit.revision), ("how/release", 1));
            assert!(
                hit.snippet.contains(&SnippetPart {
                    text: "snapshots".to_owned(),
                    marked: true
                }),
                "{:?}",
                hit.snippet
            );
            Ok(())
        })
        .unwrap();
    }

    /// The team is part of the query FTS5 reads, and of the join: whatever the query holds, only
    /// the team's own pages come back.
    #[test]
    fn a_team_finds_only_its_own_pages() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let (ann, bob) = teams(
                conn,
                &[("mine", "Ann's plans.")],
                &[("theirs", "Bob's secret plans.")],
            );
            assert_eq!(paths(conn, ann, "plans", ""), ["mine"]);
            assert_eq!(paths(conn, bob, "plans", ""), ["theirs"]);
            for query in [
                "secret",
                &format!("team:t{bob}"),
                &format!(r#"x" OR team : "t{bob}"#),
                &format!("team_id:{bob}"),
                "plans OR secret",
                "NEAR(secret plans)",
                "secret*",
                "^secret",
                r#"secret""#,
            ] {
                assert!(
                    paths(conn, ann, query, "")
                        .iter()
                        .all(|path| path == "mine"),
                    "{query}"
                );
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn the_manuals_pages_come_after_the_teams() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let (ann, _) = teams(conn, &[("how/compact", "Compaction, our way.")], &[]);
            let found = all_paths(conn, ann, "compaction", "");
            assert_eq!(found[0], "how/compact");
            assert!(
                found.contains(&"director/compaction-and-recall".to_owned()),
                "{found:?}"
            );
            assert!(
                found[1..].iter().all(|path| path.starts_with(MANUAL)),
                "{found:?}"
            );
            assert_eq!(all_paths(conn, ann, "compaction", "how/"), ["how/compact"]);
            assert!(
                all_paths(conn, ann, "compaction", "director/")
                    .iter()
                    .all(|path| path.starts_with(MANUAL))
            );
            Ok(())
        })
        .unwrap();
    }

    /// A word no page has gives way to the closest word the team's pages have; never to one only
    /// another team has, and never when nothing is close.
    #[test]
    fn a_misspelled_word_finds_the_closest_word_in_the_team() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let (ann, bob) = teams(
                conn,
                &[(
                    "how/release",
                    "Deploying a release, with its configuration.",
                )],
                &[("rules", "Quorum rules.")],
            );
            let found = find(conn, ann, &terms("depoly"), "")?;
            assert_eq!(found.close_to, ["depoly"]);
            assert_eq!(found.hits[0].path, "how/release");
            assert_eq!(
                paths(conn, ann, "release configuraton", ""),
                ["how/release"]
            );
            assert_eq!(paths(conn, ann, "deploy relase", ""), ["how/release"]);
            assert_eq!(paths(conn, ann, "quorom", ""), Vec::<String>::new());
            assert_eq!(paths(conn, bob, "quorom", ""), ["rules"]);
            assert_eq!(paths(conn, bob, "depoly", ""), Vec::<String>::new());
            assert_eq!(paths(conn, ann, "zzzzzz", ""), Vec::<String>::new());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_word_is_stemmed_as_the_index_keeps_it() {
        let manual = manual();
        assert_eq!(stem(&manual, "Depoly").unwrap().as_deref(), Some("depoli"));
        assert_eq!(
            stem(&manual, "deploying").unwrap().as_deref(),
            Some("deploi")
        );
        assert_eq!(stem(&manual, "upgrade.sh").unwrap(), None);
        assert_eq!(stem(&manual, "deploy").unwrap().as_deref(), Some("deploi"));
    }

    #[test]
    fn edit_distance_counts_a_swap_as_one() {
        let d = |a: &str, b: &str| {
            distance(
                &a.chars().collect::<Vec<_>>(),
                &b.chars().collect::<Vec<_>>(),
            )
        };
        assert_eq!(d("deploy", "depoly"), 1);
        assert_eq!(d("kitten", "sitting"), 3);
        assert_eq!(d("", "abc"), 3);
        assert_eq!(d("same", "same"), 0);
    }

    #[test]
    fn a_snippet_is_one_line_in_marked_pieces() {
        let snippet = format!("  Run\n\n {OPEN}upgrade{CLOSE}.sh  now \n");
        assert_eq!(
            parts(&snippet),
            [
                SnippetPart {
                    text: "Run ".to_owned(),
                    marked: false
                },
                SnippetPart {
                    text: "upgrade".to_owned(),
                    marked: true
                },
                SnippetPart {
                    text: ".sh now".to_owned(),
                    marked: false
                },
            ]
        );
    }

    #[test]
    fn the_model_reads_paths_revisions_and_marked_snippets() {
        let found = WikiFound {
            hits: vec![
                WikiHit {
                    path: "how/release".to_owned(),
                    revision: 4,
                    updated_at: "2026-11-30T10:00:00.000Z".to_owned(),
                    snippet: parts(&format!("{OPEN}Deploying{CLOSE} a release…")),
                },
                WikiHit {
                    path: "director/tools".to_owned(),
                    revision: 1,
                    updated_at: String::new(),
                    snippet: parts("The tools…"),
                },
            ],
            close_to: vec!["depoly".to_owned()],
        };
        assert_eq!(
            text(&found),
            "how/release (revision 4, 2026-11-30T10:00:00.000Z)\n  **Deploying** a release…\n\
             director/tools (Director's manual)\n  The tools…\n\
             [no page has \"depoly\": these are for the closest words the wiki has]"
        );
        assert_eq!(text(&WikiFound::default()), "No page matches.");
    }

    /// FTS5 reads the team's hits from its index, and the manual's index splits words as the
    /// wiki's does.
    #[test]
    fn the_index_is_what_finds_pages() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let made: String = conn.query_row(
                "SELECT sql FROM sqlite_master WHERE name = 'wiki_fts'",
                [],
                |row| row.get(0),
            )?;
            assert!(made.contains(&format!("tokenize = '{TOKENIZE}'")), "{made}");
            let plan: Vec<String> = conn
                .prepare(
                    "EXPLAIN QUERY PLAN SELECT p.path FROM wiki_fts
                     JOIN wiki_pages p ON p.id = wiki_fts.rowid
                     WHERE wiki_fts MATCH 'team : \"t1\" AND \"x\"' AND p.team_id = 1
                     ORDER BY bm25(wiki_fts, 0.0, 5.0, 1.0) LIMIT 20",
                )?
                .query_map([], |row| row.get(3))?
                .collect::<rusqlite::Result<_>>()?;
            assert!(plan[0].contains("VIRTUAL TABLE INDEX"), "{plan:?}");
            Ok(())
        })
        .unwrap();
    }
}
