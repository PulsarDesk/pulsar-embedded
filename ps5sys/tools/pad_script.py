#!/usr/bin/env python3
"""Writes an inputtest script that drives the Pulsar app on the console with the virtual pad.

    pad_script.py "open; id 123456789; connect; wait 5000; text test1234; done; wait 12000; menu" > script

Steps (separated by ';'):
    open            Cross on the home screen's "Enter ID" card
    id <digits>     type on the digit pad (1 2 3 / 4 5 6 / 7 8 9 / delete 0 connect), focus starts on 5
    connect, done   Triangle
    text <chars>    type on the password keyboard (four rows of ten keys), focus starts on t
    menu            hold Options for 1.3 s (the in-stream menu)
    wait <ms>       pause
    <button> [ms]   any inputtest button name (cross, circle, up, options+circle, ...)
"""
import sys

GAP = 130
ROWS = ["1234567890", "qwertyuiop", "asdfghjkl@", "zxcvbnm.-_"]


def moves(position, target):
    row, col = position
    out = []
    out += ["down"] * max(0, target[0] - row) + ["up"] * max(0, row - target[0])
    out += ["right"] * max(0, target[1] - col) + ["left"] * max(0, col - target[1])
    return out


def main():
    lines = ["wait 500"]

    def press(name, ms=70):
        lines.append(f"press {name} {ms}")
        lines.append(f"wait {GAP}")

    for step in sys.argv[1].split(";"):
        words = step.split()
        if not words:
            continue
        command = words[0]
        if command == "open":
            press("cross")
            lines.append("wait 700")
        elif command == "id":
            position = (1, 1)
            for digit in words[1]:
                d = int(digit)
                target = (3, 1) if d == 0 else ((d - 1) // 3, (d - 1) % 3)
                for move in moves(position, target):
                    press(move)
                press("cross")
                position = target
        elif command == "text":
            position = (1, 4)
            for char in words[1]:
                target = next((r, keys.index(char)) for r, keys in enumerate(ROWS) if char in keys)
                for move in moves(position, target):
                    press(move)
                press("cross")
                position = target
        elif command in ("connect", "done"):
            press("triangle")
        elif command == "menu":
            press("options", 1300)
        elif command == "wait":
            lines.append(f"wait {words[1]}")
        else:
            press(command, int(words[1]) if len(words) > 1 else 70)
    print("\n".join(lines))


if __name__ == "__main__":
    main()
