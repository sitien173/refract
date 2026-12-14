"""Tiny notes CLI. Usage: python3 cli.py save <file> <text>"""

import sys


def save(path, text):
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(text + "\n")
    print("Sucessfully saved")


def main(argv):
    if len(argv) != 4 or argv[1] != "save":
        print("usage: cli.py save <file> <text>", file=sys.stderr)
        return 2
    save(argv[2], argv[3])
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
