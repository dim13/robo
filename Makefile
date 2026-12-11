# Go tools, the C firmware image for the plotter, and the tests of all three trees.
H8PREFIX ?= $(HOME)/opt/h8300-elf
export PATH := $(H8PREFIX)/bin:$(PATH)

all: build firmware

build:
	go build ./...

firmware:
	$(MAKE) -C firmware-c

toolchain:
	cd firmware-c && PREFIX=$(H8PREFIX) ./toolchain.sh

test:
	go test ./...
	cd firmware && cargo test --release
	cd firmware-c/hostsim && cargo test --release

clean:
	$(MAKE) -C firmware-c clean
	cd firmware && cargo clean
	cd firmware-c/hostsim && cargo clean

.PHONY: all build firmware toolchain test clean
