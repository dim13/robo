#!/bin/sh
# Build the h8300-elf cross toolchain: binutils, GCC (C only, with libgcc) and newlib.
# Patched for a 64-bit double, as in the original firmware (stock h8300-elf has a 32-bit one).
#   PREFIX  install directory (default ~/opt/h8300-elf)
#   WORK    download and build directory (default ./toolchain-build)
#   DEPS    prefix of gmp, mpfr, mpc and isl (default: brew --prefix, else /usr/local)
# Takes 15-30 minutes. Each stage is skipped when its result is already installed.
set -e
BINUTILS=binutils-2.47
GCC=gcc-16.2.0
NEWLIB=newlib-4.6.0.20260123
NEWLIB_SHA512=ffa16d6465c0b429264c46395fa760fbcf072d3ff86e87330ba1f483efcfe66393ef83b03932759444a0ebeaef94d3ca58a59e91ab7b97b2a6ac6be2e7589657

PREFIX=${PREFIX:-$HOME/opt/h8300-elf}
WORK=${WORK:-$PWD/toolchain-build}
DEPS=${DEPS:-$(brew --prefix 2>/dev/null || echo /usr/local)}
J=$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)
GNU=https://ftp.gnu.org/gnu
export PATH=$PREFIX/bin:$PATH
# An empty LIBRARY_PATH element means "current directory", which GCC's configure rejects.
export LIBRARY_PATH=$DEPS/lib

fetch() { # url
	f=$(basename "$1")
	[ -f "$f" ] || curl -fsSLO "$1"
}

mkdir -p "$WORK/src"
cd "$WORK/src"
fetch $GNU/gnu-keyring.gpg
for u in $GNU/binutils/$BINUTILS.tar.xz $GNU/gcc/$GCC/$GCC.tar.xz; do
	fetch "$u"
	fetch "$u.sig"
	gpgv --keyring ./gnu-keyring.gpg "$(basename "$u").sig" "$(basename "$u")"
done
fetch https://sourceware.org/pub/newlib/$NEWLIB.tar.gz
echo "$NEWLIB_SHA512  $NEWLIB.tar.gz" | shasum -a 512 -c -
for t in $BINUTILS.tar.xz $GCC.tar.xz $NEWLIB.tar.gz; do
	[ -d "${t%.tar.*}" ] || tar xf "$t"
done

# 64-bit double: DFmode as on h8300-linux, with libgcc's soft-fp routines for it,
# and newlib's libm following the compiler instead of assuming 32 bits.
sed -i.orig 's/^#define DOUBLE_TYPE_MODE	SFmode$/#define DOUBLE_TYPE_MODE	DFmode/' \
	$GCC/gcc/config/h8300/h8300.h
grep -q 'DOUBLE_TYPE_MODE	DFmode' $GCC/gcc/config/h8300/h8300.h
# soft-fp assumes a 32-bit int (bitfields, internals); its interface uses fixed modes only.
echo '$(soft-fp-objects) : INTERNAL_CFLAGS += -mint32' > $GCC/libgcc/config/h8300/t-softfp-int32
sed -i.orig '/^h8300-\*-elf\*)/,/;;/s|tmake_file="$tmake_file h8300/t-h8300 t-fpbit"|tmake_file="$tmake_file h8300/t-linux t-softfp-sfdf t-softfp h8300/t-softfp-int32"|' \
	$GCC/libgcc/config.host
grep -q 'h8300/t-linux t-softfp-sfdf t-softfp h8300/t-softfp-int32"$' $GCC/libgcc/config.host
grep -q '__SIZEOF_DOUBLE__ == 4' $NEWLIB/newlib/libc/include/machine/ieeefp.h ||
	sed -i.orig '/defined (__H8300SX__)$/,/^#endif/{
		s/^#define _FLOAT_ARG float$/#if __SIZEOF_DOUBLE__ == 4\
&/
		s/^#define _DOUBLE_IS_32BITS$/&\
#endif/
	}' $NEWLIB/newlib/libc/include/machine/ieeefp.h
grep -q '__SIZEOF_DOUBLE__ == 4' $NEWLIB/newlib/libc/include/machine/ieeefp.h

if [ ! -x "$PREFIX/bin/h8300-elf-ld" ]; then
	mkdir -p "$WORK/binutils" && cd "$WORK/binutils"
	"$WORK/src/$BINUTILS/configure" --target=h8300-elf --prefix="$PREFIX" \
		--disable-nls --disable-werror --disable-gdb --disable-sim --disable-gprofng
	make -j"$J"
	make install
fi

if [ ! -x "$PREFIX/bin/h8300-elf-gcc" ]; then
	mkdir -p "$WORK/gcc" && cd "$WORK/gcc"
	"$WORK/src/$GCC/configure" --target=h8300-elf --prefix="$PREFIX" \
		--enable-languages=c --without-headers --with-newlib \
		--disable-nls --disable-shared --disable-threads --disable-libssp \
		--disable-libquadmath --disable-libgomp --disable-libatomic \
		--with-gmp="$DEPS" --with-mpfr="$DEPS" --with-mpc="$DEPS" --with-isl="$DEPS"
	make -j"$J" all-gcc
	make -j"$J" all-target-libgcc
	make install-gcc install-target-libgcc
fi

if [ ! -f "$PREFIX/h8300-elf/lib/h8300s/libm.a" ]; then
	mkdir -p "$WORK/newlib" && cd "$WORK/newlib"
	"$WORK/src/$NEWLIB/configure" --target=h8300-elf --prefix="$PREFIX" \
		--disable-newlib-supplied-syscalls --enable-newlib-reent-small \
		--disable-newlib-io-float --disable-nls
	make -j"$J"
	make install
fi

h8300-elf-gcc --version | head -1
