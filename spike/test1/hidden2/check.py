import sys, unittest
sys.path.insert(0, "/work/lib")
from pylib import argparse, configparser, textwrap


def cp(s, **k):
    c = configparser.ConfigParser(**k); c.read_string(s); return c


class Hidden(unittest.TestCase):
    def test_a(self):
        c = cp("[DEFAULT]\ny=0\n[a]\nx=1\n"); self.assertEqual(c.get("a", "x", vars={"x": "9"}), "9")
        self.assertEqual(c.get("a", "x"), "1"); self.assertEqual(c.get("a", "y"), "0")
    def test_b(self):
        p = argparse.ArgumentParser(); p.add_argument("f", nargs="*", default="d"); self.assertEqual(p.parse_args([]).f, "d")
        p = argparse.ArgumentParser(); p.add_argument("f", nargs="*"); self.assertEqual(p.parse_args([]).f, []); self.assertEqual(p.parse_args(["q"]).f, ["q"])
    def test_c(self):
        self.assertEqual(textwrap.wrap("   aa bb cc", 8), ["   aa bb", "cc"]); self.assertEqual(textwrap.wrap("aa   bb", 4), ["aa", "bb"])
    def test_d_basic(self):
        c = cp("[a]\nx= 1, b ,,c,\ne=\n"); self.assertEqual(c.getlist("a", "x"), ["1", "b", "c"]); self.assertEqual(c.getlist("a", "e"), [])
    def test_d_sep(self): self.assertEqual(cp("[a]\nx=1; 2\n").getlist("a", "x", sep=";"), ["1", "2"])
    def test_d_fallback(self):
        c = cp("[a]\nx=1\n"); self.assertEqual(c.getlist("a", "n", fallback=["z"]), ["z"]); self.assertIsNone(c.getlist("a", "n", fallback=None))
        with self.assertRaises(configparser.NoOptionError): c.getlist("a", "n")
    def test_d_raw_vars(self):
        c = cp("[a]\nx=%(v)s,2\n"); self.assertEqual(c.getlist("a", "x", vars={"v": "7"}), ["7", "2"]); self.assertEqual(c.getlist("a", "x", raw=True), ["%(v)s", "2"])
    def test_d_proxy(self):
        s = cp("[a]\nx=1,2\ny=1|2\n")["a"]; self.assertEqual(s.getlist("x"), ["1", "2"]); self.assertEqual(s.getlist("n", fallback=["q"]), ["q"])
        self.assertIsNone(s.getlist("n")); self.assertEqual(s.getlist("y", sep="|"), ["1", "2"])
    def test_d_getint(self): self.assertEqual(cp("[a]\nx=5\n")["a"].getint("x"), 5)
    def test_e(self):
        self.assertEqual(textwrap.wrap_paragraphs("aa bb cc\n\n\n \ndd", 5), "aa bb\ncc\n\ndd"); self.assertIn("wrap_paragraphs", textwrap.__all__)
    def test_e_kwargs(self): self.assertEqual(textwrap.wrap_paragraphs("a b\n\nc", 10, initial_indent="> "), "> a b\n\n> c")


unittest.main(verbosity=0)
