"""Tests of the parts of review/openrouter.py that need no network.

    python -I -m unittest discover -s review -p "test_*.py"
"""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import openrouter as o  # noqa: E402


class Areas(unittest.TestCase):
    def test_folders_files_and_left_out(self):
        files = ["a/x.rs", "a/b/y.cjs", "a/tests/z.rs", "a/readme.md", "ab/w.rs", "c.rs"]
        self.assertEqual(o.files_of(["a", "!a/tests", "c.rs"], files), ["a/x.rs", "a/b/y.cjs", "c.rs"])

    def test_every_area_names_something_that_exists(self):
        files = o.tracked()
        for name, patterns in o.AREAS.items():
            self.assertTrue(o.files_of(patterns, files), name)


class Parts(unittest.TestCase):
    def test_lines_are_numbered(self):
        self.assertIn("2| b", o.numbered("f.rs", "a\nb"))

    def test_groups_stay_under_the_limit_and_keep_every_file(self):
        text = {f"f{n}.rs": "x\n" * 100 for n in range(10)}
        groups = o.parts(list(text), text.get, most=1000)
        self.assertEqual([p for g in groups for p, _ in g], list(text))
        self.assertTrue(all(sum(len(t) for _, t in g) <= 1000 for g in groups))

    def test_a_file_too_large_is_cut_and_says_so(self):
        groups = o.parts(["big.rs"], lambda _: "line\n" * 1000, most=500)
        self.assertEqual(len(groups), 1)
        self.assertIn("the rest is left out", groups[0][0][1])


class Requests(unittest.TestCase):
    def test_thinking_leaves_room_for_the_answer(self):
        body = o.request_body("m", "s", "c")
        self.assertLess(body["reasoning"]["max_tokens"] * 2, body["max_tokens"])
        self.assertLessEqual(body["max_tokens"], 65_536)


class Answers(unittest.TestCase):
    def test_control_and_direction_characters_are_removed(self):
        self.assertEqual(o.clean("a\x1b[31mb\u202ec\n\td"), "a[31mbc\n\td")

    def test_names_of_models_are_safe_file_names(self):
        self.assertEqual(o.short("nvidia/nemotron-3-ultra-550b-a55b:free"), "nemotron-3-ultra-550b-a55b")
        for model in ["x/../../evil:free", "a\\..\\b", "x/:free"]:
            self.assertNotRegex(o.short(model), r"[/\\:]")
        self.assertEqual(o.short("x/../../evil:free"), "evil")

    def test_the_prompt_takes_the_guide_with_its_braces(self):
        told = o.ASK.replace("{guide}", "fn f() { }").replace("{area}", "pages", 1)
        self.assertIn("fn f() { }", told)
        self.assertIn("code to review: pages", told)


if __name__ == "__main__":
    unittest.main()
