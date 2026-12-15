from tests.helpers import NotesCase


class CliTest(NotesCase):
    def test_add_then_list_and_show(self) -> None:
        code, out = self.run_cli("add", "--title", "Groceries", "--body", "milk and eggs")
        self.assertEqual((code, out), (0, "n0001\n"))
        self.assertIn("n0001  Groceries", self.run_cli("list")[1])
        code, out = self.run_cli("show", "n0001")
        self.assertEqual(code, 0)
        self.assertIn("milk and eggs", out)

    def test_search_finds_words_of_title_and_body(self) -> None:
        self.run_cli("add", "--title", "Groceries", "--body", "milk and eggs")
        self.run_cli("add", "--title", "Trip", "--body", "book a train")
        self.assertIn("n0001", self.run_cli("search", "MILK")[1])
        self.assertNotIn("n0001", self.run_cli("search", "train")[1])

    def test_reindex_rebuilds_the_index(self) -> None:
        self.run_cli("add", "--title", "Groceries", "--body", "milk")
        self.assertEqual(self.run_cli("reindex")[0], 0)
        self.assertIn("n0001", self.run_cli("search", "groceries")[1])

    def test_show_of_a_missing_note_returns_one(self) -> None:
        self.assertEqual(self.run_cli("show", "n0404")[0], 1)
