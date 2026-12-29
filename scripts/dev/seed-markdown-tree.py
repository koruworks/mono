# SPDX-License-Identifier: MPL-2.0

"""Write a folder of Markdown files, to see how Koru does with a lot of them.

    python scripts/dev/seed-markdown-tree.py D:\\tmp\\koru-5k 5000

Every file is in the one folder, `page-0001.md` and so on, because Koru's
Markdown import takes files and not folders: pick them all in *Import Markdown
files*, a thousand at a time if the picker will not take more. Each links to
the next, and every tenth has a task.

The same command writes the same files. The folder must be new or empty, so
nothing of yours is written over.
"""

import argparse
import pathlib

WORDS = (
    "interview field sample paper method result budget travel archive lens "
    "harvest signal draft review orchard winter river station notebook ledger"
).split()


def page(number: int, count: int, width: int) -> str:
    topic = [WORDS[(number // step + step) % len(WORDS)] for step in (1, 3, 7)]
    following = number % count + 1
    lines = [
        f"# {topic[0].capitalize()} {topic[1]} {number:0{width}}",
        "",
        f"Notes on the {topic[2]}, page {number} of {count}.",
        "",
        f"See also [the next page](page-{following:0{width}}.md).",
    ]
    if number % 10 == 0:
        lines += ["", f"- [ ] Check the {topic[2]} of page {number}"]
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("folder", type=pathlib.Path)
    parser.add_argument("count", type=int, nargs="?", default=5000)
    args = parser.parse_args()
    if args.count < 1:
        parser.error("count must be at least 1")
    args.folder.mkdir(parents=True, exist_ok=True)
    if any(args.folder.iterdir()):
        parser.error(f"{args.folder} is not empty")
    width = max(4, len(str(args.count)))
    for number in range(1, args.count + 1):
        file = args.folder / f"page-{number:0{width}}.md"
        file.write_text(page(number, args.count, width), encoding="utf-8", newline="\n")
    print(f"{args.count} files in {args.folder}")


if __name__ == "__main__":
    main()
