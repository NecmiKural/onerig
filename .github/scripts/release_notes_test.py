import unittest

from release_notes import notes, reflow


class Notes(unittest.TestCase):
    def test_features_and_fixes_are_told_and_the_rest_is_listed(self):
        text = notes([
            ("a1", "feat(web)!: a night map", "It was day.\nNow it is not."),
            ("b2", "fix: a lost letter", ""),
            ("c3", "docs: the plan", "Long story."),
            ("d4", "Merge something", ""),
        ])
        self.assertEqual(text, "\n".join([
            "## New", "", "### a night map (a1)", "", "It was day. Now it is not.", "",
            "## Fixed", "", "### a lost letter (b2)", "",
            "## Also", "", "- docs: the plan (c3)", "- Merge something (d4)", "",
        ]))

    def test_an_empty_section_is_left_out(self):
        self.assertEqual(notes([("a1", "ci: faster", "")]), "## Also\n\n- ci: faster (a1)\n")

    def test_paragraphs_become_one_line_and_lists_and_code_stay(self):
        body = "One\ntwo.\n\n- first\n  goes on\n- second\n\n```\na\nb\n```\nafter"
        self.assertEqual(
            reflow(body),
            "One two.\n\n- first goes on\n- second\n\n```\na\nb\n```\nafter",
        )

    def test_trailers_go_and_nobody_is_mentioned(self):
        body = "Send `@lane x` or @lane x to a@b.c.\n\nCo-Authored-By: X <x@y.z>"
        self.assertEqual(reflow(body), "Send `@lane x` or @<!-- -->lane x to a@b.c.")


if __name__ == "__main__":
    unittest.main()
