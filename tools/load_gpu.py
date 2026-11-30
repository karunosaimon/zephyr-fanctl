#!/usr/bin/env python3
"""GPU load generator for the vBIOS observation window.

Runs continuous matmuls on GPU 0 until killed. Intensity is set by
matrix size and an optional sleep between iterations:

  --n 4096 --sleep 0.007   ~ moderate load (~50-70 % utilization)
  --n 8192 --sleep 0       ~ full load (~95-100 % utilization)
"""

import argparse

import torch


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, default=8192)
    ap.add_argument("--sleep", type=float, default=0.0)
    args = ap.parse_args()

    if not torch.cuda.is_available():
        raise SystemExit("no CUDA device")

    x = torch.randn(args.n, args.n, device="cuda")
    y = torch.randn(args.n, args.n, device="cuda")

    while True:
        z = x @ y
        x.copy_(z)
        torch.cuda.synchronize()
        if args.sleep > 0:
            import time

            time.sleep(args.sleep)


if __name__ == "__main__":
    main()
