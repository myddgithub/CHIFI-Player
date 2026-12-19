#!/usr/bin/env python3
"""Slice a vocal stem by lyric lines, run SOFA, and restore whole-track times.

SOFA's Chinese dictionary expects space-separated toneless pinyin. This wrapper
keeps the original characters and tone numbers, then writes align.json plus a
merged TextGrid on the vocal stem's own timeline, which starts at 0.
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
import wave
from pathlib import Path

PAD_SECS = 0.40
SILENCE = {"", "sp", "ap", "sil", "pau", "<eps>", "eps", "br", "cl"}
LRC_TIME = re.compile(r"\[(\d{1,3}):(\d{2})(?:[.:](\d{1,3}))?\]")
CJK = re.compile(r"[\u3400-\u9fff]")


def log(message: str) -> None:
    print(message, flush=True)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Align vocal lyrics with SOFA")
    parser.add_argument("--vocals", required=True)
    parser.add_argument("--lyrics", required=True)
    parser.add_argument("--sofa-dir", required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--dictionary", required=True)
    parser.add_argument("--out-align", required=True)
    parser.add_argument("--out-textgrid", required=True)
    parser.add_argument("--work-dir", required=True)
    parser.add_argument("--time-shift", type=float, default=0.0)
    parser.add_argument("--prepare-only", action="store_true")
    parser.add_argument("--keep-work", action="store_true")
    return parser.parse_args()


def read_text(path: Path) -> str:
    data = path.read_bytes()
    if data.startswith(b"\xff\xfe"):
        return data.decode("utf-16-le")
    if data.startswith(b"\xfe\xff"):
        return data.decode("utf-16-be")
    return data.decode("utf-8-sig")


def wav_duration(path: Path) -> float:
    with wave.open(str(path), "rb") as wav:
        return wav.getnframes() / float(wav.getframerate())


def slice_wav(src: Path, dest: Path, start: float, end: float) -> None:
    with wave.open(str(src), "rb") as wav:
        rate = wav.getframerate()
        channels = wav.getnchannels()
        width = wav.getsampwidth()
        frames = wav.getnframes()
        start_frame = max(0, min(frames, int(round(start * rate))))
        end_frame = max(start_frame + 1, min(frames, int(round(end * rate))))
        wav.setpos(start_frame)
        payload = wav.readframes(end_frame - start_frame)
    with wave.open(str(dest), "wb") as out:
        out.setnchannels(channels)
        out.setsampwidth(width)
        out.setframerate(rate)
        out.writeframes(payload)


def parse_lyrics(text: str, duration: float, shift: float) -> list[dict]:
    lines = []
    synced = False
    for raw in text.splitlines():
        stamps = list(LRC_TIME.finditer(raw))
        body = LRC_TIME.sub("", raw).strip()
        if not body or body.startswith("[") and body.endswith("]"):
            continue
        if stamps:
            synced = True
            for stamp in stamps:
                minutes = int(stamp.group(1))
                seconds = int(stamp.group(2))
                frac = stamp.group(3) or "0"
                scale = 10 ** len(frac)
                time = minutes * 60 + seconds + int(frac) / scale + shift
                lines.append({"time": max(0.0, time), "text": body})
        else:
            lines.append({"time": None, "text": body})
    if not lines:
        raise SystemExit("lyrics file has no singable lines")
    if not synced:
        raise SystemExit("lyrics need line timestamps; load or save a synced LRC first")

    lines.sort(key=lambda item: item["time"])
    segments = []
    for index, item in enumerate(lines):
        start = item["time"]
        if index + 1 < len(lines):
            end = lines[index + 1]["time"]
        else:
            end = min(duration, start + 8.0)
        # A long gap before the next line is an interlude, not part of this line.
        if end - start > 8.0:
            end = min(duration, start + 8.0)
        if end <= start:
            end = min(duration, start + 0.4)
        segments.append(
            {
                "start": start,
                "end": end,
                "text": item["text"],
                "line_idx": index,
            }
        )
    return segments


def padded_bounds(segments: list[dict], duration: float) -> list[tuple[float, float]]:
    bounds = []
    for index, segment in enumerate(segments):
        start = max(0.0, segment["start"] - PAD_SECS)
        end = min(duration, segment["end"] + PAD_SECS)
        if index > 0:
            prev_end = segments[index - 1]["end"]
            start = max(start, (prev_end + segment["start"]) * 0.5)
        if index + 1 < len(segments):
            next_start = segments[index + 1]["start"]
            end = min(end, (segment["end"] + next_start) * 0.5)
        if end <= start:
            end = min(duration, start + 0.2)
        bounds.append((start, end))
    return bounds


def load_dictionary(path: Path) -> set[str]:
    words = set()
    for raw in read_text(path).splitlines():
        parts = raw.split()
        if parts:
            words.add(parts[0].lower())
    return words


def normalize_pinyin(token: str) -> str:
    token = token.lower().replace("u:", "v").replace("ü", "v")
    # opencpop-extension keeps ju/qu/xu/yu, and writes lü/nü as lv/nv.
    return (
        token.replace("lü", "lv")
        .replace("nü", "nv")
        .replace("lve", "lve")
        .replace("nve", "nve")
    )


def line_tokens(text: str, dictionary: set[str]) -> list[dict]:
    try:
        from pypinyin import Style, lazy_pinyin
    except ImportError as exc:
        raise SystemExit("pypinyin is required: pip install pypinyin") from exc

    chars = [ch for ch in text if CJK.match(ch) or ch.isascii() and ch.isalnum()]
    if not chars:
        return []
    plain = lazy_pinyin(chars, style=Style.NORMAL, errors=lambda item: list(item))
    tones = lazy_pinyin(chars, style=Style.TONE3, neutral_tone_with_five=True, errors=lambda item: list(item))
    tokens = []
    for char, py, tone_py in zip(chars, plain, tones):
        if not CJK.match(char):
            lab = re.sub(r"[^A-Za-z]", "", char).lower()
            if not lab:
                continue
            tokens.append({"text": char, "pinyin": lab, "tone": None, "lab": lab})
            continue
        lab = normalize_pinyin(py if isinstance(py, str) else "".join(py))
        tone_text = tone_py if isinstance(tone_py, str) else "".join(tone_py)
        tone = None
        match = re.search(r"([1-5])$", tone_text)
        if match:
            tone = int(match.group(1))
        if lab not in dictionary:
            log(f"dictionary miss: {char} -> {lab}")
            continue
        tokens.append({"text": char, "pinyin": lab, "tone": tone, "lab": lab})
    return tokens


def parse_textgrid(path: Path) -> dict[str, list[dict]]:
    text = read_text(path)
    if "name = " in text:
        return parse_long_textgrid(text)
    return parse_short_textgrid(text)


def parse_long_textgrid(text: str) -> dict[str, list[dict]]:
    tiers: dict[str, list[dict]] = {}
    current = None
    start = end = None
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith("name = "):
            current = line.split("=", 1)[1].strip().strip('"')
            tiers.setdefault(current, [])
            start = end = None
        elif line.startswith("xmin = ") and current is not None:
            start = float(line.split("=", 1)[1])
        elif line.startswith("xmax = ") and current is not None:
            end = float(line.split("=", 1)[1])
        elif line.startswith("text = ") and current is not None and start is not None and end is not None:
            label = line.split("=", 1)[1].strip().strip('"').replace('""', '"')
            tiers[current].append({"start": start, "end": end, "text": label})
            start = end = None
    return tiers


def parse_short_textgrid(text: str) -> dict[str, list[dict]]:
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    tiers: dict[str, list[dict]] = {}
    index = 0
    while index < len(lines):
        if lines[index].strip('"') != "IntervalTier" or index + 1 >= len(lines):
            index += 1
            continue
        name = lines[index + 1].strip('"')
        index += 4
        if index >= len(lines):
            break
        count = int(float(lines[index]))
        index += 1
        intervals = []
        for _ in range(count):
            if index + 2 >= len(lines):
                break
            start = float(lines[index])
            end = float(lines[index + 1])
            label = lines[index + 2].strip('"').replace('""', '"')
            intervals.append({"start": start, "end": end, "text": label})
            index += 3
        tiers[name] = intervals
    return tiers


def is_silence(label: str) -> bool:
    return label.strip().lower() in SILENCE


def phones_inside(phones: list[dict], start: float, end: float, offset: float) -> list[dict]:
    found = []
    for phone in phones:
        mid = (phone["start"] + phone["end"]) * 0.5
        if start <= mid < end and not is_silence(phone["text"]):
            found.append(
                {
                    "label": phone["text"],
                    "start_secs": phone["start"] + offset,
                    "end_secs": phone["end"] + offset,
                }
            )
    return found


def run_sofa(args: argparse.Namespace, work: Path) -> None:
    sofa = Path(args.sofa_dir)
    model = Path(args.model)
    dictionary = Path(args.dictionary)
    if model.suffix.lower() == ".onnx":
        script = sofa / "onnx_infer.py"
        command = [
            sys.executable,
            str(script),
            "--onnx",
            str(model),
            "--folder",
            str(work),
            "--dictionary",
            str(dictionary),
            "--in_format",
            "lab",
            "--out_formats",
            "textgrid",
            "--save_confidence",
        ]
    else:
        script = sofa / "infer.py"
        command = [
            sys.executable,
            str(script),
            "--ckpt",
            str(model),
            "--folder",
            str(work),
            "--dictionary",
            str(dictionary),
            "--in_format",
            "lab",
            "--out_formats",
            "textgrid",
            "--save_confidence",
            "--mode",
            "force",
        ]
    if not script.is_file():
        raise SystemExit(f"missing {script}")
    log(" ".join(command))
    completed = subprocess.run(command, cwd=str(sofa))
    if completed.returncode != 0:
        raise SystemExit(f"SOFA exited with {completed.returncode}")


def write_outputs(path_align: Path, path_grid: Path, syllables: list[dict], duration: float) -> None:
    align = {
        "version": 1,
        "source_stem": "vocals",
        "aligner": "sofa",
        "offset_secs": 0.0,
        "syllables": syllables,
    }
    path_align.write_text(json.dumps(align, ensure_ascii=False, indent=2), encoding="utf-8")

    def tier(name: str, items: list[tuple[float, float, str]]) -> str:
        covered = []
        cursor = 0.0
        for start, end, label in items:
            if start > cursor + 1e-4:
                covered.append((cursor, start, ""))
            covered.append((start, max(end, start), label))
            cursor = max(cursor, end)
        if duration > cursor + 1e-4:
            covered.append((cursor, duration, ""))
        lines = [
            "        class = \"IntervalTier\"",
            f"        name = \"{name}\"",
            "        xmin = 0",
            f"        xmax = {duration}",
            f"        intervals: size = {len(covered)}",
        ]
        for index, (start, end, label) in enumerate(covered, start=1):
            safe = label.replace('"', '""')
            lines.extend(
                [
                    f"        intervals [{index}]:",
                    f"            xmin = {start}",
                    f"            xmax = {end}",
                    f"            text = \"{safe}\"",
                ]
            )
        return "\n".join(lines)

    words = [(item["start_secs"], item["end_secs"], item["text"]) for item in syllables]
    pinyin = [
        (
            item["start_secs"],
            item["end_secs"],
            f"{item['pinyin']}{item['tone']}" if item.get("tone") else item["pinyin"],
        )
        for item in syllables
    ]
    phones = []
    for item in syllables:
        for phone in item["phones"]:
            phones.append((phone["start_secs"], phone["end_secs"], phone["label"]))
    body = [
        'File type = "ooTextFile"',
        'Object class = "TextGrid"',
        "",
        "xmin = 0",
        f"xmax = {duration}",
        "tiers? <exists>",
        "size = 3",
        "item []:",
        "    item [1]:",
        tier("WD", words),
        "    item [2]:",
        tier("PY", pinyin),
        "    item [3]:",
        tier("phones", phones),
    ]
    path_grid.write_text("\n".join(body) + "\n", encoding="utf-8")


def main() -> None:
    args = parse_args()
    vocals = Path(args.vocals)
    lyrics = Path(args.lyrics)
    work = Path(args.work_dir)
    if work.exists():
        shutil.rmtree(work)
    work.mkdir(parents=True)
    duration = wav_duration(vocals)
    dictionary = load_dictionary(Path(args.dictionary))
    segments = parse_lyrics(read_text(lyrics), duration, args.time_shift)
    bounds = padded_bounds(segments, duration)
    prepared = []
    for index, (segment, (start, end)) in enumerate(zip(segments, bounds)):
        tokens = line_tokens(segment["text"], dictionary)
        if not tokens:
            log(f"skip empty line {index}")
            continue
        stem = f"line{index:03d}"
        slice_wav(vocals, work / f"{stem}.wav", start, end)
        (work / f"{stem}.lab").write_text(" ".join(token["lab"] for token in tokens) + "\n", encoding="utf-8")
        prepared.append({"stem": stem, "offset": start, "line_idx": segment["line_idx"], "tokens": tokens})
        log(f"{stem} {start:.3f}-{end:.3f} {' '.join(token['lab'] for token in tokens)}")
    if not prepared:
        raise SystemExit("no lyric syllables to align")
    if args.prepare_only:
        log(f"prepared {len(prepared)} segments")
        return

    run_sofa(args, work)
    syllables = []
    for segment in prepared:
        grid = work / "TextGrid" / f"{segment['stem']}.TextGrid"
        if not grid.is_file():
            raise SystemExit(f"missing SOFA output {grid}")
        tiers = parse_textgrid(grid)
        words = [item for item in tiers.get("words", []) if not is_silence(item["text"])]
        phones = tiers.get("phones", [])
        tokens = segment["tokens"]
        if len(words) != len(tokens):
            log(f"{segment['stem']}: SOFA words {len(words)} != lyrics {len(tokens)}")
        count = min(len(words), len(tokens))
        for index in range(count):
            token = tokens[index]
            word = words[index]
            start = word["start"] + segment["offset"]
            end = word["end"] + segment["offset"]
            syllables.append(
                {
                    "index": len(syllables),
                    "line_idx": segment["line_idx"],
                    "text": token["text"],
                    "pinyin": token["pinyin"],
                    "tone": token["tone"],
                    "start_secs": start,
                    "end_secs": end,
                    "confidence": None,
                    "phones": phones_inside(phones, word["start"], word["end"], segment["offset"]),
                }
            )
    if not syllables:
        raise SystemExit("SOFA returned no syllables")
    write_outputs(Path(args.out_align), Path(args.out_textgrid), syllables, duration)
    log(f"wrote {len(syllables)} syllables")
    if not args.keep_work:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
