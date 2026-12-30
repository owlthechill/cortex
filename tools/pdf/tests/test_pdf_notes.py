#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11,<3.15"
# dependencies = ["docling-core", "markdown-it-py", "pypdfium2"]
# ///
"""Offline tests. They need no language model and no Docling models."""

import random
import sys
import tempfile
import unittest
from argparse import Namespace
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import pdf_notes as pn


def block(page, text, heading=0):
    return {"page": page, "heading": heading, "text": text}


class Chapters(unittest.TestCase):
    def check(self, total, chapters):
        """Every page is in exactly one chapter."""
        pages = [p for c in chapters for p in range(c["first"], c["last"] + 1)]
        self.assertEqual(pages, list(range(1, total + 1)))

    def test_short_pdf_is_one_unit(self):
        self.assertEqual(len(pn.chapters_of(12, [(0, "A", 1), (0, "B", 5)])), 1)

    def test_no_bookmarks(self):
        chapters = pn.chapters_of(101, [])
        self.check(101, chapters)
        self.assertEqual(chapters[-1], {"title": "Pages 101-101", "first": 101, "last": 101})

    def test_book_under_one_root(self):
        marks = [(0, "Book", 1), (1, "One", 10), (2, "One.a", 12), (1, "Two", 60), (1, "Three", 90)]
        chapters = pn.chapters_of(120, marks)
        self.check(120, chapters)
        self.assertEqual([c["title"] for c in chapters], ["Book", "One", "Two", "Three"])

    def test_random_outlines_never_lose_a_page(self):
        dice = random.Random(1)
        for _ in range(3000):
            total = dice.randint(41, 900)
            marks = [(dice.randint(0, 4), f"T{i}", dice.randint(1, total)) for i in range(dice.randint(1, 60))]
            if dice.random() < 0.7:
                marks.sort(key=lambda m: m[2])
            self.check(total, pn.chapters_of(total, marks))

    def test_what_all_leaves_out(self):
        for title in ("Index", "Table of Contents", "References", "Front matter", "Copyright Page"):
            self.assertFalse(pn.is_content({"title": title}), title)
        for title in ("Indexes and B-trees", "Covering spaces", "3 References and pointers"):
            self.assertTrue(pn.is_content({"title": title}), title)

    def test_ranges(self):
        self.assertEqual(pn.parse_ranges("1, 3-5", 9, "pages"), [(1, 1), (3, 5)])
        for bad in ("0", "5-3", "10", "x", "", "1,,2", "-3"):
            with self.assertRaises(pn.Stop):
                pn.parse_ranges(bad, 9, "pages")


class Blocks(unittest.TestCase):
    def test_every_kind_of_item(self):
        from docling_core.types.doc import (
            BoundingBox, DocItemLabel, DoclingDocument, ProvenanceItem, TableCell, TableData,
        )

        doc = DoclingDocument(name="x")
        at = lambda n: ProvenanceItem(page_no=n, bbox=BoundingBox(l=0, t=0, r=1, b=1), charspan=(0, 1))
        doc.add_heading("Locks", level=2, prov=at(3))
        doc.add_text(DocItemLabel.TEXT, "A lock\nguards data.", prov=at(3))
        group = doc.add_list_group()
        doc.add_list_item("first", parent=group, prov=at(4))
        cell = lambda t, r, c: TableCell(text=t, start_row_offset_idx=r, end_row_offset_idx=r + 1,
                                         start_col_offset_idx=c, end_col_offset_idx=c + 1, column_header=r == 0)
        data = TableData(num_rows=2, num_cols=2,
                         table_cells=[cell("Lock", 0, 0), cell("Cost", 0, 1), cell("spin", 1, 0), cell("9 ns", 1, 1)])
        doc.add_table(data, caption=doc.add_text(DocItemLabel.CAPTION, "Table 1: Costs", prov=at(4)), prov=at(4))
        doc.add_picture(caption=doc.add_text(DocItemLabel.CAPTION, "Figure 2: Queue", prov=at(5)), prov=at(5))
        doc.add_text(DocItemLabel.FORMULA, "", orig="a = b c 2", prov=at(5))
        doc.add_code("x = 1", prov=at(6))
        found = pn.blocks_of(doc)
        text = "\n".join(b["text"] for b in found)
        self.assertEqual((found[0]["heading"], found[0]["page"]), (2, 3))
        self.assertIn("A lock guards data.", text)
        self.assertIn("- first", text)
        self.assertRegex(text, r"\| spin +\| 9 ns +\|")
        self.assertEqual(text.count("Table 1: Costs"), 1)
        self.assertEqual(text.count("Figure 2: Queue"), 1)
        self.assertIn("[Formula, read as raw text: a = b c 2]", text)
        self.assertIn("```\nx = 1\n```", text)


class Splitting(unittest.TestCase):
    def test_nothing_lost_and_nothing_too_long(self):
        dice = random.Random(2)
        for _ in range(300):
            limit, blocks, count = dice.choice([400, 1500, 5000]), [], 0
            for page in range(7, 7 + dice.randint(1, 40)):
                for _ in range(dice.randint(0, 6)):
                    size = dice.choice([3, 40, 40, 300]) if dice.random() < 0.98 else 9000
                    words = [f"w{count + i}" for i in range(size)]
                    count += size
                    joint = "\n" if dice.random() < 0.1 else " "
                    blocks.append(block(page, joint.join(words), int(dice.random() < 0.15)))
            if not blocks:
                continue
            parts = pn.split_parts(blocks, limit)
            self.assertLessEqual(max(pn.tokens(p["text"]) for p in parts), limit * 1.02)
            glued = "".join("".join(p["text"].split()) for p in parts)
            glued = glued.replace("(continued)", "")
            import re
            glued = re.sub(r"\[p\.\d+\]#*", "", glued)
            self.assertEqual(glued, "".join(f"w{i}" for i in range(count)))
            self.assertTrue(all(p["text"].startswith("[p. ") for p in parts))
            self.assertTrue(all(a["last"] <= b["last"] for a, b in zip(parts, parts[1:])))


class Tidy(unittest.TestCase):
    def tidy(self, text):
        return pn.tidy(text, "source.pdf", 5, 9)

    def test_pages(self):
        link = lambda n: f"[p. {n}](source.pdf#page={n})"
        for given in ("[p. 6]", "[p.6]", "[P. 6]", "[page 6]", "[p. 6](http://evil)", "[p. 6, 99]"):
            self.assertEqual(self.tidy(f"x {given}"), f"x {link(6)}", given)
        self.assertEqual(self.tidy("x [pp. 6-8]"), f"x {link(6)}, {link(8)}")
        self.assertEqual(self.tidy("x [p. 4]"), "x")
        self.assertEqual(self.tidy("`a[p. 6]`"), "`a[p. 6]`")

    def test_code_is_kept(self):
        code = "```c\nif (a[i](x) < b) { *p = &q; }\n```"
        self.assertEqual(self.tidy(code), code)

    def test_random_markdown_is_harmless(self):
        bits = ["[", "]", "(", ")", "!", "<", ">", "`", "``", "```", "~~~", "\n", "\n\n", "    ", "- ", "> ",
                "1. ", "\\", "http://evil.example", "<img src=x>", "[a](http://evil.example)", "![a](b)",
                "[a]: http://evil.example", "[a]", "[p. 6]", ":", "|", "a", " ", "\t", "<!--", "-->", "&lt;", '"']
        dice = random.Random(3)
        refused = 0
        for _ in range(30000):
            text = "".join(dice.choice(bits) for _ in range(dice.randint(1, 25)))
            try:
                self.assertTrue(pn.is_harmless(self.tidy(text)), text)
            except pn.BadOutput:
                refused += 1
        self.assertLess(refused, 30)

    def test_checker_sees_bad_things(self):
        for bad in ("[a](http://e)", "![a](source.pdf#page=6)", "<b>", "<http://e.example>",
                    "[a]\n\n[a]: http://e", "[a](source.pdf#page=6x)", "[a](../../source.pdf#page=6)"):
            self.assertFalse(pn.is_harmless(bad), bad)


class Quiz(unittest.TestCase):
    def test_bad_questions_are_dropped(self):
        import json
        good = {"question": "Q", "correct": "a", "wrong": ["b", "c", "d"], "explanation": "e", "page": 6}
        bad = [{**good, "wrong": ["a", "c", "d"]}, {**good, "wrong": ["b"]}, {"question": "Q"}, "x", None]
        odd = [{**good, "page": 77}, {**good, "page": "6"}]
        found = pn.read_quiz("Sure! " + json.dumps({"questions": [good, *bad, *odd]}), 5, 9)
        self.assertEqual([q[4] for q in found], [6, None, None])
        with self.assertRaises(pn.BadOutput):
            pn.read_quiz(json.dumps({"questions": [good]}), 5, 9)


class FailingReader:
    """Page 3 cannot be read the first time."""

    def __init__(self):
        self.calls = []

    def convert(self, first, last):
        self.calls.append((first, last))
        failed = {3: "broken"} if first <= 3 <= last and len(self.calls) == 1 else {}
        return {"blocks": [block(p, f"text {p}") for p in range(first, last + 1) if p not in failed],
                "failed": failed}


class Files(unittest.TestCase):
    def setUp(self):
        self.place = tempfile.TemporaryDirectory()
        self.addCleanup(self.place.cleanup)
        self.folder = Path(self.place.name)

    def test_a_failed_page_is_never_saved_as_done(self):
        chapter, reader = {"first": 1, "last": 30}, FailingReader()
        with self.assertRaises(pn.NotesError):
            pn.read_chapter(chapter, self.folder, reader, False)
        blocks, empty = pn.read_chapter(chapter, self.folder, reader, False)
        self.assertEqual((len(blocks), empty), (30, []))
        self.assertEqual(reader.calls, [(1, 20), (21, 30), (1, 20)])

    def test_gaps_are_named(self):
        _, empty = pn.read_chapter({"first": 1, "last": 9}, self.folder, FailingReader(), True)
        self.assertEqual(empty, [3])

    def test_no_writing_through_links(self):
        (self.folder / "real").mkdir()
        (self.folder / "link").symlink_to(self.folder / "real")
        with self.assertRaises(pn.Stop):
            pn.save(self.folder / "link" / "work" / "a.md", "x")
        self.assertEqual(list((self.folder / "real").iterdir()), [])

    def test_names(self):
        for title in ("../../etc/passwd", "a/b\\c", "..", "", "\u202eevil", "x" * 900, "C: [a] #1"):
            name = pn.safe_name(title, "Chapter")
            self.assertTrue(name and name not in (".", ".."), title)
            self.assertNotRegex(name, r"[/\\\[\]#:]")
            self.assertLess(len(name.encode()), 130)

    def test_not_a_pdf(self):
        (self.folder / "a.pdf").write_text("hello")
        with self.assertRaises(pn.Stop):
            pn.read_outline(self.folder / "a.pdf")


class Json(unittest.TestCase):
    def test_chapters_with_page_numbers_and_no_model(self):
        import io
        import json

        import pypdfium2

        class Fake:
            def __init__(self, path):
                pass

            def convert(self, first, last):
                # The second chapter (pages 26 to 50) has no text at all.
                pages = [] if first > 25 else range(first, last + 1)
                return {"blocks": [block(n, f"page {n} " + "word " * 30) for n in pages], "failed": {}}

            def close(self):
                pass

        with tempfile.TemporaryDirectory() as folder:
            pdf = Path(folder) / "book.pdf"
            document = pypdfium2.PdfDocument.new()
            for _ in range(50):
                document.new_page(100, 100)
            document.save(pdf)
            real, pn.Reader = pn.Reader, Fake
            try:
                out = io.StringIO()
                args = Namespace(pdf=pdf, out=Path(folder) / "work", pages=None, chapters=None,
                                 all=False, allow_gaps=False)
                pn.chapters_as_json(args, out)
            finally:
                pn.Reader = real
        chapters = json.loads(out.getvalue())["chapters"]
        self.assertEqual([(c["first"], c["last"]) for c in chapters], [(1, 25)])
        self.assertEqual(chapters[0]["blocks"][-1]["page"], 25)


class Servers(unittest.TestCase):
    def test_only_local_addresses(self):
        self.assertEqual(pn.require_local("http://192.168.1.5:1234/v1"), "http://192.168.1.5:1234")
        for bad in ("https://api.openai.com/v1", "http://8.8.8.8", "file:///etc/passwd", "http://localhost.evil.example"):
            with self.assertRaises(pn.Stop):
                pn.require_local(bad)

    def test_choice_is_asked_for(self):
        chapters = pn.chapters_of(100, [])
        nothing = Namespace(pages=None, chapters=None, all=False)
        with self.assertRaises(pn.Stop):
            pn.choose(chapters, 100, nothing)
        self.assertEqual(len(pn.choose(chapters, 100, Namespace(pages=None, chapters="2-3", all=False))), 2)


if __name__ == "__main__":
    unittest.main()
