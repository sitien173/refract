from tests.helpers import NotesCase


class TagTest(NotesCase):
    def setUp(self) -> None:
        super().setUp()
        self.run_cli("add", "--title", "Groceries", "--body", "milk")
        self.run_cli("add", "--title", "Trip", "--body", "train")

    def test_tag_add_list_and_remove(self) -> None:
        self.assertEqual(self.run_cli("tag", "add", "n0001", "Home")[0], 0)
        self.assertEqual(self.run_cli("list", "--tag", "HOME")[1], "n0001  Groceries\n")
        self.run_cli("tag", "remove", "n0001", "home")
        self.assertEqual(self.run_cli("list", "--tag", "home")[1], "")

    def test_search_finds_a_tag_until_it_is_removed(self) -> None:
        self.run_cli("tag", "add", "n0002", "work")
        self.assertIn("n0002", self.run_cli("search", "work")[1])
        self.run_cli("tag", "remove", "n0002", "work")
        self.assertNotIn("n0002", self.run_cli("search", "work")[1])
