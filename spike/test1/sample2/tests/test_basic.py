import unittest

from pylib import argparse, configparser, textwrap


class BasicTest(unittest.TestCase):
    def test_argparse(self):
        p = argparse.ArgumentParser()
        p.add_argument("--n", type=int)
        self.assertEqual(p.parse_args(["--n", "3"]).n, 3)

    def test_configparser(self):
        c = configparser.ConfigParser()
        c.read_string("[a]\nx = 1\n")
        self.assertEqual(c.getint("a", "x"), 1)

    def test_textwrap(self):
        self.assertEqual(textwrap.wrap("aa bb cc", 5), ["aa bb", "cc"])
