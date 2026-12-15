from notes import store
from tests.helpers import NotesCase


class StoreTest(NotesCase):
    def test_save_and_load_round_trip(self) -> None:
        note = {"id": "n0001", "title": "A", "body": "b", "created": "2024-01-01T00:00:00Z"}
        store.save(note)
        self.assertEqual(store.load("n0001"), note)

    def test_next_id_follows_the_largest_id(self) -> None:
        store.save({"id": "n0007", "title": "A", "body": "", "created": "x"})
        self.assertEqual(store.next_id(), "n0008")
