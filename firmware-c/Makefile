# Firmware image for the plotter (main.mot) and a host library for the simulator (host).
CROSS	?= h8300-elf-
CC	= $(CROSS)gcc
OBJCOPY	= $(CROSS)objcopy
SIZE	= $(CROSS)size
WARN	= -Wall -Wextra -Wno-unused-parameter
CFLAGS	= -ms -Os -std=gnu11 -ffreestanding -fwrapv -fno-strict-aliasing \
	  -fno-math-errno -ffunction-sections -fdata-sections $(WARN) -Iinclude
LDFLAGS	= -ms -nostartfiles -T h8s.ld -Wl,--gc-sections -Wl,-Map=build/cc100.map
LDLIBS	= -lm -lc -lgcc

HOSTCC	?= cc
HOSTCFLAGS = -std=gnu11 -O1 -g -fwrapv -fno-strict-aliasing $(WARN) -Iinclude

SRCS	= $(wildcard src/*.c)
OBJS	= $(SRCS:src/%.c=build/%.o) build/blobs.o
HOSTOBJS = $(SRCS:src/%.c=build/host/%.o) build/host/blobs.o

all: main.mot

main.mot: build/cc100.elf
	$(OBJCOPY) -O srec $< $@
	$(SIZE) $<

build/cc100.elf: $(OBJS) h8s.ld
	$(CC) $(LDFLAGS) -o $@ $(OBJS) $(LDLIBS)

build/%.o: src/%.c include/*.h | build
	$(CC) $(CFLAGS) -c -o $@ $<

build/%.o: src/%.S | build
	$(CC) -ms -c -o $@ $<

host: build/host/libcc100.a

build/host/libcc100.a: $(HOSTOBJS)
	$(AR) rcs $@ $^

build/host/%.o: src/%.c include/*.h | build
	$(HOSTCC) $(HOSTCFLAGS) -c -o $@ $<

build/host/%.o: src/%.S | build
	$(HOSTCC) -c -o $@ $<

build:
	mkdir -p build/host

clean:
	rm -rf build main.mot

.PHONY: all host clean
