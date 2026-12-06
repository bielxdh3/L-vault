#!/usr/local/bin/python
"""Offline ONNX adapter for the existing local embedding subprocess contract."""

from __future__ import annotations

import json
from pathlib import Path
import sys

import numpy as np
import onnxruntime as ort
from tokenizers import Tokenizer


MAX_TOKENS = 256


def main() -> int:
    if len(sys.argv) != 3 or sys.argv[1] != "--model":
        return 2
    model_path = Path(sys.argv[2]).resolve(strict=True)
    tokenizer = Tokenizer.from_file(str(model_path.parent / "tokenizer.json"))
    tokenizer.enable_truncation(max_length=MAX_TOKENS)
    encoded = json.load(sys.stdin)
    if not isinstance(encoded, dict) or set(encoded) != {"schema", "text"} or encoded["schema"] != 1:
        return 2
    if not isinstance(encoded["text"], str):
        return 2
    tokens = tokenizer.encode(encoded["text"])
    input_ids = np.asarray([tokens.ids], dtype=np.int64)
    attention_mask = np.asarray([tokens.attention_mask], dtype=np.int64)
    values = {
        "input_ids": input_ids,
        "attention_mask": attention_mask,
        "token_type_ids": np.zeros_like(input_ids),
    }
    session = ort.InferenceSession(str(model_path), providers=["CPUExecutionProvider"])
    feed = {item.name: values[item.name] for item in session.get_inputs()}
    hidden = session.run(None, feed)[0]
    mask = attention_mask.astype(np.float32)[..., None]
    pooled = (hidden * mask).sum(axis=1) / np.clip(mask.sum(axis=1), 1e-9, None)
    vector = pooled[0].astype(np.float64).tolist()
    sys.stdout.write(json.dumps({"schema": 1, "embedding": vector}, separators=(",", ":")))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
