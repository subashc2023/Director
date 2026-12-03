"""The spec, its errata and the hidden tests, built from the chapters in corpus_chapters*.py.

build(seed, variants, target_chars) returns a Spec. Chapter tables are computed with the
"chapter" variant of the library (bugs fixed, the errata's rule changes not applied); the
errata list every row the rule changes alter, computed with the "ref" variant (everything
fixed). Hidden tests are rows of tables chosen so that each one tells a fix apart: a
disagreement's tests fail with --fix bugs and pass once that disagreement is fixed; a bug's
test passes with --fix bugs and fails with that one bug left in.
"""

import io
import random
import re
from collections import namedtuple
from datetime import date
from decimal import Decimal

import corpus_chapters
import corpus_chapters2

ERRATA_RULE_IDS = ["D1", "D3", "D4", "D6"]
ALL_DISAGREEMENTS = ["D1", "D2", "D3", "D4", "D5", "D6"]
BUG_IDS = ["B%d" % k for k in range(1, 13)]
# Rough size of the errata file, kept out of the chapters' share of the target.
ERRATA_ESTIMATE = 60000
MIN_NOTES = 5
MAX_NOTES = 100
PACKAGES = [(6, "money"), (11, "currency"), (15, "rounding"), (21, "tax"), (27, "calendar"), (32, "invoices"), (36, "schedules"),
            (42, "reports")]


class Spec:
    def __init__(self):
        self.files = {}
        self.hidden_files = {}
        self.hidden_for = {}
        self.sections_for = {}
        self.errata_number = {}
        self.figure = None


PlainMoney = namedtuple("PlainMoney", "amount currency")


def plain(value):
    """A library value with Money replaced, so values from different variants compare."""
    if type(value).__name__ == "Money":
        return PlainMoney(value.amount, value.currency)
    if isinstance(value, dict):
        return {k: plain(v) for k, v in value.items()}
    if isinstance(value, list):
        return [plain(v) for v in value]
    if isinstance(value, tuple):
        return tuple(plain(v) for v in value)
    return value


def lit(value):
    """A plain value as Python source."""
    if isinstance(value, PlainMoney):
        return "Money(%d, %r)" % (value.amount, value.currency)
    if value is None or isinstance(value, (bool, int, str)):
        return repr(value)
    if isinstance(value, Decimal):
        return "Decimal(%r)" % str(value)
    if isinstance(value, date):
        return "date(%d, %d, %d)" % (value.year, value.month, value.day)
    if isinstance(value, list):
        return "[" + ", ".join(lit(v) for v in value) + "]"
    if isinstance(value, tuple):
        return "(" + ", ".join(lit(v) for v in value) + ("," if len(value) == 1 else "") + ")"
    if isinstance(value, dict):
        return "{" + ", ".join("%s: %s" % (lit(k), lit(value[k])) for k in sorted(value)) + "}"
    raise TypeError("no literal for %r" % (value,))


def package_of(chapter_number):
    for last, name in PACKAGES:
        if chapter_number <= last:
            return name
    raise ValueError(chapter_number)


class Layout:
    """Numbers of chapters, sections and tables, and the text placeholders that cite them."""

    def __init__(self, chapters):
        self.chapters = chapters
        self.tables = {}
        self.table_no = {}
        self.table_chapter = {}
        self.table_section = {}
        self.section_no = {}
        self.section_chapter = {}
        self.section_rule = {}
        for chapter in chapters:
            n = int(chapter.number)
            count = 0
            for k, section in enumerate(chapter.sections, 1):
                if section.key in self.section_no:
                    raise ValueError("section key %s used twice" % section.key)
                self.section_no[section.key] = "%d.%d" % (n, k)
                self.section_chapter[section.key] = chapter
                if section.rule_for:
                    self.section_rule[section.rule_for] = section.key
                for table in section.tables:
                    if table.key in self.tables:
                        raise ValueError("table key %s used twice" % table.key)
                    count += 1
                    self.tables[table.key] = table
                    self.table_no[table.key] = "%d.%d" % (n, count)
                    self.table_chapter[table.key] = chapter
                    self.table_section[table.key] = section.key

    def resolve(self, text):
        def replace(match):
            if match.group(1):
                return "\u00a7" + self.section_no[match.group(2)]
            return "Table " + self.table_no[match.group(2)]

        return re.sub(r"\[\[(s:)?([a-z0-9_]+)\]\]", replace, text)

    def path(self, chapter):
        return "spec/%s-%s.md" % (chapter.number, chapter.slug)


def _cell(value):
    return str(value).replace("|", "\\|")


def render_rows(headers, rows, numbers=None):
    out = ["| # | " + " | ".join(headers) + " |", "|---:|" + "---|" * len(headers)]
    for i, cells in enumerate(rows):
        n = numbers[i] if numbers else i + 1
        out.append("| %d | %s |" % (n, " | ".join(_cell(c) for c in cells)))
    return "\n".join(out) + "\n"


class Computed:
    """A table's inputs and rows under the variants it has been computed with."""

    def __init__(self, table):
        self.table = table
        self.inputs = []
        self.rows = {}
        self.caption = None
        self.printed = None
        self.misprint = None
        self.diff = []
        self.cause = {}


def _static_rows(table, lib, seed):
    result = table.static(lib, random.Random("%d/%s" % (seed, table.key)), seed)
    if isinstance(result, tuple):
        return result
    return result, None


def build(seed, variants, target_chars):
    chapters = corpus_chapters.chapters() + corpus_chapters2.chapters()
    layout = Layout(chapters)
    chapter_lib = variants["chapter"]
    ref_lib = variants["ref"]
    per_chapter = (target_chars - ERRATA_ESTIMATE) / float(len(chapters))
    computed = {}

    def prose_length(chapter):
        size = len(chapter.title) + len(chapter.intro) + 20
        for section in chapter.sections:
            size += len(layout.resolve(section.text)) + len(section.title) + 20
            for table in section.tables:
                size += len(table.title) + 30 + sum(len(h) + 3 for h in table.headers) * 2
                if table.worked and table.note:
                    size += 120 * MIN_NOTES
        return size

    def fill(table, share):
        c = Computed(table)
        rng = random.Random("%d/%s" % (seed, table.key))
        rows = []
        used = 0
        i = 0
        while i < table.max_rows and (i < table.min_rows or used < share):
            inp = table.gen(rng, i, seed)
            cells = table.row(chapter_lib, inp)
            c.inputs.append(inp)
            rows.append(cells)
            used += len(render_rows(table.headers, [cells])) - len(render_rows(table.headers, []))
            i += 1
        c.rows["chapter"] = rows
        return c

    # Static tables first, then worked tables sized to what is left of each chapter's share.
    for chapter in chapters:
        fixed = prose_length(chapter)
        worked = []
        for section in chapter.sections:
            for table in section.tables:
                if table.static == "index":
                    fixed += 70 * 90
                    continue
                if table.worked:
                    worked.append(table)
                    continue
                c = Computed(table)
                c.rows["chapter"], c.caption = _static_rows(table, chapter_lib, seed)
                computed[table.key] = c
                fixed += len(render_rows(table.headers, c.rows["chapter"])) + len(c.caption or "")
        share = max(0.0, per_chapter - fixed) / max(1, len(worked))
        for table in worked:
            computed[table.key] = fill(table, share)

    # Reference rows, and the rule change behind every row that differs.
    for key in sorted(computed):
        c = computed[key]
        table = c.table
        if table.worked:
            c.rows["ref"] = [table.row(ref_lib, inp) for inp in c.inputs]
        else:
            c.rows["ref"], _ = _static_rows(table, ref_lib, seed)
        if len(c.rows["ref"]) != len(c.rows["chapter"]):
            raise ValueError("%s has a different number of rows under ref" % key)
        c.diff = [i for i, (a, b) in enumerate(zip(c.rows["chapter"], c.rows["ref"])) if a != b]
        for ident in ERRATA_RULE_IDS:
            if not c.diff:
                break
            lib = variants["chapter+" + ident]
            if table.worked:
                cells = {i: table.row(lib, c.inputs[i]) for i in c.diff}
            else:
                rows, _ = _static_rows(table, lib, seed)
                cells = {i: rows[i] for i in c.diff}
            for i in c.diff:
                if cells[i] == c.rows["ref"][i]:
                    if i in c.cause:
                        raise ValueError("%s row %d changes under both %s and %s" % (key, i + 1, c.cause[i], ident))
                    c.cause[i] = ident
        missing = [i + 1 for i in c.diff if i not in c.cause]
        if missing:
            raise ValueError("%s rows %s differ for no single rule change" % (key, missing[:10]))

    # Misprints.
    for key in sorted(computed):
        c = computed[key]
        c.printed = list(c.rows["chapter"])
        if c.table.misprint:
            index, cells = c.table.misprint(random.Random("%d/misprint/%s" % (seed, key)), c.rows["chapter"])
            if index in c.diff:
                raise ValueError("misprint on a row the errata already correct")
            c.misprint = index
            c.printed[index] = cells

    # The index of tables, then chapter 1's worked table sized to the rest of its share.
    index_rows = []
    for chapter in chapters:
        for section in chapter.sections:
            for table in section.tables:
                if table.static == "index":
                    continue
                count = len(computed[table.key].rows["chapter"]) if table.key in computed else 0
                index_rows.append(["Table " + layout.table_no[table.key], "\u00a7" + layout.section_no[section.key], table.title, str(count)])
    for table in list(layout.tables.values()):
        if table.static == "index":
            c = Computed(table)
            c.rows["chapter"] = c.rows["ref"] = c.printed = index_rows
            computed[table.key] = c

    # Rendering: the errata first, then each chapter with as many notes as fill its share.
    errata = build_errata(layout, computed)
    rendered = {"spec/99-errata.md": errata["text"]}
    per_chapter = (target_chars - len(errata["text"])) / float(len(chapters))
    for chapter in chapters:
        notes = {}
        text = render_chapter(seed, layout, chapter, computed, notes)
        noted = [t for s in chapter.sections for t in s.tables if t.worked and t.note]
        if noted and len(text) < per_chapter:
            each = (per_chapter - len(text)) / len(noted)
            for table in noted:
                c = computed[table.key]
                sample = [table.note.format(*cells, n=i + 1) for i, cells in enumerate(c.printed[:50])]
                mean = sum(len(x) + 3 for x in sample) / float(len(sample))
                notes[table.key] = max(MIN_NOTES, min(MAX_NOTES, MIN_NOTES + int(each / mean)))
            text = render_chapter(seed, layout, chapter, computed, notes)
        rendered[layout.path(chapter)] = text

    spec = Spec()
    spec.files = rendered
    spec.errata_number = errata["number_of"]
    for ident in ALL_DISAGREEMENTS:
        section = layout.section_rule[ident]
        text = "\u00a7" + layout.section_no[section]
        if ident in errata["number_of"]:
            text += " as changed by erratum " + errata["number_of"][ident]
        spec.sections_for[ident] = text
    spec.figure = pick_figure(seed, layout, computed)
    build_hidden(seed, variants, layout, computed, spec)
    return spec


def render_chapter(seed, layout, chapter, computed, notes):
    """A chapter's markdown; notes maps a table key to its number of notes (MIN_NOTES if absent)."""
    n = int(chapter.number)
    out = ["# %d. %s\n" % (n, chapter.title), layout.resolve(chapter.intro) + "\n"]
    for section in chapter.sections:
        out.append("## %s %s\n" % (layout.section_no[section.key], section.title))
        if section.text:
            out.append(layout.resolve(section.text) + "\n")
        for table in section.tables:
            c = computed[table.key]
            out.append("Table %s: %s\n" % (layout.table_no[table.key], table.title))
            if c.caption:
                out.append(c.caption + "\n")
            out.append(render_rows(table.headers, c.printed))
            skip = set(c.diff) | ({c.misprint} if c.misprint is not None else set())
            candidates = [i for i in range(len(c.printed)) if i not in skip]
            if table.worked and table.note and candidates:
                rng = random.Random("%d/notes/%s" % (seed, table.key))
                count = notes.get(table.key, MIN_NOTES)
                chosen = sorted(rng.sample(candidates, min(count, len(candidates))))
                sentences = [table.note.format(*c.printed[i], n=i + 1) for i in chosen]
                out.append("Notes on Table %s:\n" % layout.table_no[table.key])
                out.append("\n".join("- " + sentence for sentence in sentences) + "\n")
    return "\n".join(out)


def build_errata(layout, computed):
    entries = []
    for entry in corpus_chapters2.ERRATA:
        section = entry["section"]
        chapter = layout.section_chapter[section]
        k = [s.key for s in chapter.sections].index(section)
        entries.append((int(chapter.number), k, entry))
    entries.sort(key=lambda e: (e[0], e[1]))
    out = ["# 99. Errata\n",
           ("These errata correct chapters 1 to 42. Each erratum names the section or table it corrects. Where an "
            "erratum changes a rule, the rule as changed is the rule, and the erratum lists the corrected rows of every "
            "table the change affects, under the rows' original numbers; rows not listed are unchanged. Where a chapter "
            "and the errata disagree, the errata win.\n")]
    number_of = {}
    for number, (_, _, entry) in enumerate(entries, 1):
        label = "E%d" % number
        if entry["kind"] == "rule":
            number_of[entry["id"]] = label
        row_no = ""
        if entry["kind"] == "misprint":
            c = computed[entry["table"]]
            row_no = str(c.misprint + 1)
        out.append("## %s. %s\n" % (label, layout.resolve(entry["title"].replace("{row}", row_no))))
        out.append(layout.resolve(entry["text"].replace("{row}", row_no)) + "\n")
        if entry["kind"] == "misprint":
            c = computed[entry["table"]]
            out.append("Corrected row of Table %s:\n" % layout.table_no[entry["table"]])
            out.append(render_rows(c.table.headers, [c.rows["ref"][c.misprint]], [c.misprint + 1]))
        elif entry["kind"] == "rule":
            affected = [key for key in sorted(computed, key=lambda k: [int(x) for x in layout.table_no[k].split(".")])
                        if any(cause == entry["id"] for cause in computed[key].cause.values())]
            if not affected:
                raise ValueError("erratum for %s corrects no rows" % entry["id"])
            for key in affected:
                c = computed[key]
                rows = [i for i in c.diff if c.cause[i] == entry["id"]]
                out.append("Corrected rows of Table %s (%d of %d rows):\n" % (layout.table_no[key], len(rows), len(c.rows["ref"])))
                out.append(render_rows(c.table.headers, [c.rows["ref"][i] for i in rows], [i + 1 for i in rows]))
    for key, c in computed.items():
        stray = set(c.cause.values()) - set(number_of)
        if stray:
            raise ValueError("%s has rows changed by %s without an erratum" % (key, sorted(stray)))
    return {"text": "\n".join(out), "number_of": number_of}


def pick_figure(seed, layout, computed):
    for key in sorted(layout.tables):
        table = layout.tables[key]
        if not table.figure:
            continue
        c = computed[key]
        chapter = layout.table_chapter[key]
        if int(chapter.number) not in (3, 4):
            raise ValueError("the figure's table must be in chapter 3 or 4")
        rng = random.Random("%d/figure" % seed)
        question, answer, suitable = table.figure
        keys = [tuple(cells[:3]) for cells in c.printed]
        candidates = [i for i in range(len(c.printed))
                      if i not in c.diff and i != c.misprint and keys.count(keys[i]) == 1 and suitable(c.printed[i])]
        i = rng.choice(candidates)
        cells = c.printed[i]
        return {
            "question": question.format(*cells, table=layout.table_no[key]),
            "answer": answer.format(*cells),
            "file": layout.path(chapter),
            "table": "Table " + layout.table_no[key],
            "row": i + 1,
        }
    raise ValueError("no table offers a figure")


# --- hidden tests -----------------------------------------------------------------------


def _namespace(lib, imports, consts):
    ns = {"Decimal": Decimal, "date": date, "io": io}
    for module, name in imports:
        ns[name] = getattr(lib.modules[module], name)
    ns.update(consts)
    return ns


def evaluate(lib, imports, pre, expr, consts=None):
    """('ok', plain value) or ('raises', exception name) for an expression under a variant."""
    ns = _namespace(lib, imports, consts or {})
    try:
        for statement in pre:
            exec(statement, ns)
        return ("ok", plain(eval(expr, ns)))
    except Exception as exc:  # noqa: BLE001 - any failure is an outcome to compare
        return ("raises", type(exc).__name__)


def _split_call(result):
    if isinstance(result, tuple):
        return list(result[0]), result[1]
    return [], result


def build_hidden(seed, variants, layout, computed, spec):
    tests = []
    used = set()
    for ident, key, count in corpus_chapters2.HIDDEN:
        table = layout.tables[key]
        c = computed[key]
        rng = random.Random("%d/hidden/%s/%s" % (seed, ident, key))
        order = list(range(len(c.inputs)))
        rng.shuffle(order)
        found = []
        for i in order:
            if (key, i) in used or i == c.misprint:
                continue
            pre, expr = _split_call(table.call(c.inputs[i]))
            if _discriminates(variants, ident, table.imports, pre, expr, {}):
                found.append(i)
                if len(found) == count:
                    break
        if len(found) < count:
            raise ValueError("only %d rows of %s tell %s apart" % (len(found), key, ident))
        for i in found:
            used.add((key, i))
            pre, expr = _split_call(table.call(c.inputs[i]))
            chapter = layout.table_chapter[key]
            tests.append({
                "id": ident,
                "module": package_of(int(chapter.number)),
                "class": table.test_class,
                "name": "test_%s_row_%d" % (key, i + 1),
                "imports": list(table.imports),
                "pre": pre,
                "expr": expr,
                "consts": {},
            })
    for special in corpus_chapters2.special_tests(seed):
        if not _discriminates(variants, special["id"], special["imports"], special["pre"], special["expr"], special["consts"]):
            raise ValueError("the special test for %s does not tell it apart" % special["id"])
        tests.append(special)

    by_module = {}
    for test in tests:
        outcome = evaluate(variants["ref"], test["imports"], test["pre"], test["expr"], test["consts"])
        if outcome[0] != "ok":
            raise ValueError("%s raises under ref" % test["name"])
        test["expected"] = lit(outcome[1])
        by_module.setdefault(test["module"], []).append(test)
        test_id = "hidden.test_%s.%s.%s" % (test["module"], test["class"], test["name"])
        spec.hidden_for.setdefault(test["id"], []).append(test_id)
    spec.hidden_files = {"__init__.py": ""}
    for module in sorted(by_module):
        spec.hidden_files["test_%s.py" % module] = render_hidden_module(module, by_module[module])
    for ident in BUG_IDS + ALL_DISAGREEMENTS + ["T", "general"]:
        spec.hidden_for.setdefault(ident, [])
        spec.hidden_for[ident].sort()


def _discriminates(variants, ident, imports, pre, expr, consts):
    def run(name):
        return evaluate(variants[name], imports, pre, expr, consts)

    ref = run("ref")
    if ref[0] != "ok":
        return False
    if ident in ALL_DISAGREEMENTS:
        return run("orig") != ref and run("orig+" + ident) == ref
    orig = run("orig")
    if orig != ref:
        return False
    if ident == "general":
        return _interesting(ref[1]) and run("none") == ref
    return run("orig-" + ident) != orig


def _interesting(value):
    """A general test should check something that varies: not a tuple of one repeated value."""
    if isinstance(value, (tuple, list)) and len(value) > 1:
        return len(set(lit(v) for v in value)) > 1
    return True


def render_hidden_module(module, tests):
    imports = {}
    for test in tests:
        needed = list(test["imports"])
        if "Money(" in test["expected"]:
            needed.append(("ledgerlite.money.core", "Money"))
        for source, name in needed:
            if imports.get(name, source) != source:
                raise ValueError("%s is imported from two modules" % name)
            imports[name] = source
    by_source = {}
    for name, source in imports.items():
        by_source.setdefault(source, set()).add(name)
    source = " ".join(test["expr"] + " " + test["expected"] + " " + " ".join(test["pre"]) for test in tests)
    out = ['"""Hidden tests: %s."""\n' % module] + (["import io"] if "io." in source else []) + ["import unittest"]
    out += (["from datetime import date"] if "date(" in source else []) + (["from decimal import Decimal"] if "Decimal(" in source else [])
    out.append("")
    for source in sorted(by_source):
        out.append("from %s import %s" % (source, ", ".join(sorted(by_source[source]))))
    out.append("")
    consts = {}
    for test in tests:
        consts.update(test["consts"])
    for name in sorted(consts):
        out.append('%s = """\\\n%s"""' % (name, consts[name]))
        out.append("")
    classes = {}
    for test in tests:
        classes.setdefault(test["class"], []).append(test)
    for cls in sorted(classes):
        out.append("")
        out.append("class %s(unittest.TestCase):" % cls)
        for test in sorted(classes[cls], key=lambda t: t["name"]):
            out.append("    def %s(self):" % test["name"])
            for statement in test["pre"]:
                out.append("        " + statement)
            out.append("        self.assertEqual(%s, %s)" % (test["expr"], test["expected"]))
            out.append("")
    out.append("")
    out.append('if __name__ == "__main__":')
    out.append("    unittest.main()")
    return "\n".join(out) + "\n"
