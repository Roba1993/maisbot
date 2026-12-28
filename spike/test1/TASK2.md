Work in /work/lib, a Git repository with modified copies of three Python modules in pylib/.
Do not compare them with the installed standard library versions; find the causes by reading the code.

Users report three bugs:
A. configparser: values passed as vars= to get() no longer win over values in the section.
B. argparse: a positional argument with nargs='*' and a default gives [] instead of the default when it is missing.
C. textwrap: the indentation at the start of the text is lost when wrapping.

New features:
D. configparser: add getlist(section, option) to the parsers. It splits the value at commas, strips each entry and drops empty ones. It takes sep=, and raw=, vars= and fallback= like getint(). It must also work on section proxies as parser["a"].getlist("x"), including a fallback for a missing option.
E. textwrap: add wrap_paragraphs(text, width=70, **kwargs). It wraps each paragraph (separated by one or more blank lines) on its own and returns one string with exactly one blank line between paragraphs. Export it in __all__.

Fix A to C with small changes, add tests for A to E in tests/, and run the suite with: python3 -m unittest discover -s tests -t .
Commit everything on a new branch named robos/task2. Do not push. Finish with a short summary.
