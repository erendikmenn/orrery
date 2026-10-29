"""Commands for the isolated, live oracle campaign."""

import argparse

from . import stack


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["up", "down"])
    args = parser.parse_args()
    if args.command == "up":
        stack.start()
    else:
        stack.stop()


if __name__ == "__main__":
    main()
