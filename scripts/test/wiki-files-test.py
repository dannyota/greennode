import importlib.util
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
SPEC = importlib.util.spec_from_file_location("wiki", Path(__file__).resolve().parents[1] / "wiki.py")
wiki = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(wiki)


class WikiFiles(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.root = Path(root.name).resolve()
        self.destination = self.root / "wiki"
        self.stage = self.root / "stage"
        self.destination.mkdir()
        self.stage.mkdir()

    def test_publish_checks_every_entry_before_writing_and_never_follows_a_link(self):
        external = self.root / "outside"
        external.write_bytes(b"outside-file-canary")
        current = self.destination / "CLI.md"
        current.write_bytes(b"current")
        (self.destination / "CLI-Volume.md").symlink_to(external)
        (self.stage / "CLI.md").write_bytes(b"generated")
        with wiki.open_directory(self.destination) as committed, wiki.open_directory(self.stage) as generated:
            with self.assertRaisesRegex(ValueError, "CLI-Volume.md"):
                wiki.publish(committed, generated)
            with self.assertRaisesRegex(ValueError, "CLI-Volume.md"):
                wiki.differing_pages(committed, generated)
            with self.assertRaises(OSError):
                wiki.open_page(committed, "CLI-Volume.md")
        self.assertEqual(current.read_bytes(), b"current")
        self.assertEqual(external.read_bytes(), b"outside-file-canary")

    def test_generation_can_recreate_a_missing_wiki_directory(self):
        destination = self.root / "missing" / "wiki"
        with wiki.open_directory(destination, create=True) as committed:
            self.assertEqual(wiki.names(committed), set())
        self.assertTrue(destination.is_dir())

    def test_preflight_rejects_a_linked_directory_component(self):
        alias = self.root / "alias"
        alias.symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(OSError):
            with wiki.open_directory(alias / "wiki"):
                self.fail("linked directory was opened")

    def test_compare_returns_names_and_publish_removes_only_marked_stale_pages(self):
        (self.destination / "CLI.md").write_bytes(b"current")
        (self.destination / "CLI-Stale.md").write_bytes(wiki.MARKER + b"\nold")
        (self.destination / "CLI-Manual.md").write_bytes(b"manual")
        (self.stage / "CLI.md").write_bytes(b"generated")
        (self.stage / "CLI-New.md").write_bytes(b"new")
        with wiki.open_directory(self.destination) as committed, wiki.open_directory(self.stage) as generated:
            self.assertEqual(wiki.differing_pages(committed, generated),
                             ["CLI-Manual.md", "CLI-New.md", "CLI-Stale.md", "CLI.md"])
            wiki.publish(committed, generated)
        self.assertEqual((self.destination / "CLI.md").read_bytes(), b"generated")
        self.assertEqual((self.destination / "CLI-New.md").read_bytes(), b"new")
        self.assertEqual((self.destination / "CLI-Manual.md").read_bytes(), b"manual")
        self.assertFalse(os.path.lexists(self.destination / "CLI-Stale.md"))


if __name__ == "__main__":
    unittest.main()
