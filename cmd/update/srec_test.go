package main

import (
	"errors"
	"fmt"
	"strings"
	"testing"
)

// rec builds an S-record with the given type, address and data.
func rec(typ byte, addr uint32, data ...byte) string {
	n := map[byte]int{'0': 2, '1': 2, '2': 3, '3': 4, '5': 2, '7': 4, '8': 3, '9': 2}[typ]
	raw := []byte{byte(n + len(data) + 1)}
	for i := n - 1; i >= 0; i-- {
		raw = append(raw, byte(addr>>(8*i)))
	}
	raw = append(raw, data...)
	var sum byte
	for _, b := range raw {
		sum += b
	}
	return fmt.Sprintf("S%c%X\r\n", typ, append(raw, ^sum))
}

func entryTable() string {
	return rec('2', 0x4000, 0, 0, 0x40, 0, 0, 0, 0x50, 0, 0, 0, 0x60, 0)
}

func TestCheck(t *testing.T) {
	testCases := []struct {
		name string
		mot  string
		err  error
	}{
		{
			name: "ok",
			mot:  rec('0', 0, 'x') + rec('1', 0, 1, 2) + entryTable() + rec('2', 0x400c, 1) + rec('8', 0x4000),
		},
		{
			name: "ok s3 s7 lf",
			mot:  strings.ReplaceAll(rec('3', 0x4000, 0, 0, 0x40, 0, 0, 0, 0x50, 0, 0, 0, 0x60, 0)+rec('7', 0x4000), "\r", ""),
		},
		{
			name: "no end",
			mot:  entryTable(),
			err:  ErrEnd,
		},
		{
			name: "after end",
			mot:  entryTable() + rec('8', 0x4000) + rec('2', 0x5000, 1),
			err:  ErrTrail,
		},
		{
			name: "lower case",
			mot:  strings.ToLower(entryTable()) + rec('8', 0x4000),
			err:  ErrRecord,
		},
		{
			name: "checksum",
			mot:  strings.Replace(entryTable(), "S210004000", "S210004001", 1) + rec('8', 0x4000),
			err:  ErrRecord,
		},
		{
			name: "count record",
			mot:  entryTable() + rec('5', 1) + rec('8', 0x4000),
			err:  ErrRecord,
		},
		{
			name: "descending",
			mot:  entryTable() + rec('2', 0x6000, 1) + rec('2', 0x5000, 1) + rec('8', 0x4000),
			err:  ErrOrder,
		},
		{
			name: "gap to page end",
			mot:  entryTable() + rec('2', 0x507f, 1) + rec('8', 0x4000),
			err:  ErrGap,
		},
		{
			name: "contiguous over page end",
			mot:  entryTable() + rec('2', 0x507e, 1) + rec('2', 0x507f, 1) + rec('8', 0x4000),
		},
		{
			name: "gap to page end below app",
			mot:  rec('1', 0x017f, 1) + entryTable() + rec('8', 0x4000),
		},
		{
			name: "past flash",
			mot:  entryTable() + rec('2', 0x3fffe, 1, 2, 3) + rec('8', 0x4000),
			err:  ErrRange,
		},
		{
			name: "no entry table",
			mot:  rec('2', 0x5000, 1) + rec('8', 0x4000),
			err:  ErrEntry,
		},
		{
			name: "entry 2 unset",
			mot:  rec('2', 0x4000, 0, 0, 0x40, 0, 0, 0, 0x50, 0) + rec('8', 0x4000),
			err:  ErrEntry,
		},
	}
	for _, tc := range testCases {
		t.Run(tc.name, func(t *testing.T) {
			if err := check([]byte(tc.mot)); !errors.Is(err, tc.err) || (err == nil) != (tc.err == nil) {
				t.Errorf("got %v, want %v", err, tc.err)
			}
		})
	}
}
