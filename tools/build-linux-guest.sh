#!/bin/sh
# Build the T1 guest: Rust std + musl, statically linked, placed at 0x8400_0000
# inside eikon's 16 MiB guest window. No riscv64-gcc needed:
#   * musl 1.2.5 is built from source with clang --target=riscv64-linux-gnu and
#     -mcmodel=medany (the prebuilt musl objects use medlow, which cannot reach
#     0x8400_0000 on riscv64: R_RISCV_HI20 is signed-32-bit absolute);
#   * Rust's std for riscv64gc-unknown-linux-musl comes from rustup;
#   * rust-lld links both with a script that puts the load image at 0x84000000.
# The sourced musl lives under target/ (ignored by git); if it is absent the
# script downloads musl-1.2.5 once.
set -e
cd "$(dirname "$0")/.."
ROOT=$PWD
LINUX=$ROOT/user/linux
MUSL_VER=1.2.5
CACHE=$ROOT/target
MUSL=$CACHE/musl-$MUSL_VER
TARGET=$CACHE/linux-guest
SHIM=$CACHE/linux-guest/shim
HOST=$(rustc -vV | sed -n 's/^host: //p')
SYSROOT=$(rustc --print sysroot)
RLLD="$SYSROOT/lib/rustlib/$HOST/bin/rust-lld"
SC="$SYSROOT/lib/rustlib/riscv64gc-unknown-linux-musl/lib/self-contained"

if ! rustup target list --installed 2>/dev/null | grep -qx riscv64gc-unknown-linux-musl; then
    echo "missing rust target riscv64gc-unknown-linux-musl (rustup target add riscv64gc-unknown-linux-musl)" >&2
    exit 1
fi
[ -x "$RLLD" ] || { echo "rust-lld not found at $RLLD" >&2; exit 1; }

if [ ! -f "$MUSL/lib/libc.a" ]; then
    if [ ! -f "$MUSL/configure" ]; then
        echo "fetching musl-$MUSL_VER..."
        mkdir -p "$CACHE"
        curl -sSL --retry 3 -o "$CACHE/musl-$MUSL_VER.tar.gz" \
            "https://musl.libc.org/releases/musl-$MUSL_VER.tar.gz"
        tar -xzf "$CACHE/musl-$MUSL_VER.tar.gz" -C "$CACHE"
    fi
    ( cd "$MUSL" && \
      CC="clang --target=riscv64-linux-gnu -mcmodel=medany -march=rv64gc -mabi=lp64d" \
      AR=llvm-ar RANLIB=llvm-ranlib \
      ./configure --target=riscv64-linux-musl --disable-shared >/dev/null && \
      make -j"$(nproc)" >/dev/null )
fi

# A tiny shim dir: our medany libc.a wins over the sysroot's medlow one; the
# sysroot ships libunwind.a but rustc asks for -lgcc_s, which is the same
# unwind implementation under the GCC name on musl targets.
mkdir -p "$SHIM"
cp -f "$MUSL/lib/libc.a" "$SHIM/libc.a"
cp -f "$SC/libunwind.a" "$SHIM/libgcc_s.a"

cd "$LINUX"
RUSTFLAGS_JSON=$(
  python3 - "$RLLD" "$MUSL" "$SC" "$SHIM" <<'PY'
import json, sys
rlld, musl, sc, shim = sys.argv[1:]
flags = [
    "-C", f"linker={rlld}",
    "-C", "link-self-contained=no",
    "-C", "relocation-model=static",
    "-C", f"link-arg=-L{shim}",
    "-C", f"link-arg={musl}/lib/crt1.o",
    "-C", f"link-arg={musl}/lib/crti.o",
    "-C", f"link-arg={sc}/crtbegin.o",
    "-C", f"link-arg={sc}/crtend.o",
    "-C", f"link-arg={musl}/lib/crtn.o",
    "-C", "link-arg=-Tlinker.ld",
    "-C", "link-arg=--no-pie",
    "-C", "link-arg=-z",
    "-C", "link-arg=max-page-size=4096",
]
print(json.dumps(flags))
PY
)
CARGO_TARGET_DIR="$TARGET" cargo build --release --offline --target riscv64gc-unknown-linux-musl \
  --config "target.riscv64gc-unknown-linux-musl.rustflags=$RUSTFLAGS_JSON"
cp -f "$TARGET/riscv64gc-unknown-linux-musl/release/linux-hello" "$ROOT/assets/linux_hello.elf"
echo "assets/linux_hello.elf: $(wc -c < "$ROOT/assets/linux_hello.elf") bytes"
