package main

import (
	"bytes"
	"encoding/hex"
	"errors"
	"fmt"
)

var (
	ErrRecord = errors.New("bad record")
	ErrOrder  = errors.New("address out of order")
	ErrGap    = errors.New("data after a gap starts on the last byte of a page")
	ErrRange  = errors.New("address outside flash")
	ErrEnd    = errors.New("no end record")
	ErrTrail  = errors.New("records after the end record")
	ErrEntry  = errors.New("entry table unset")
)

const (
	appStart = 0x4000  // first byte the loader programs
	flashEnd = 0x40000 // end of flash
	pageSize = 128     // flash programming unit
	entries  = 3       // table entries the loader checks for 0xFFFFFFFF
)

// check returns an error if the boot loader would hang, mis-program or reject
// the S-record image: it parses as the loader does and checks what it does not.
func check(mot []byte) error {
	var (
		entry = bytes.Repeat([]byte{0xff}, 4*entries)
		next  uint32 // end of the previous data record
		data  bool
		end   bool
	)
	// The loader skips bytes below 0x0E, so any line ending will do.
	recs := bytes.FieldsFunc(mot, func(r rune) bool { return r < 0x0e })
	for i, rec := range recs {
		if end {
			return fmt.Errorf("%w: record %d", ErrTrail, i+1)
		}
		typ, addr, buf, err := parse(rec)
		if err != nil {
			return fmt.Errorf("record %d: %w", i+1, err)
		}
		switch typ {
		case '0':
		case '1', '2', '3':
			if data && addr < next {
				return fmt.Errorf("%w: record %d at %#x, before %#x", ErrOrder, i+1, addr, next)
			}
			if addr >= appStart && (!data || addr != next) && addr%pageSize == pageSize-1 {
				return fmt.Errorf("%w: record %d at %#x", ErrGap, i+1, addr)
			}
			if addr+uint32(len(buf)) > flashEnd {
				return fmt.Errorf("%w: record %d at %#x", ErrRange, i+1, addr)
			}
			for j, b := range buf {
				if a := addr + uint32(j); a >= appStart && a < appStart+uint32(len(entry)) {
					entry[a-appStart] = b
				}
			}
			next, data = addr+uint32(len(buf)), true
		default:
			end = true
		}
	}
	if !end {
		return ErrEnd
	}
	for i := range entries {
		if bytes.Equal(entry[4*i:4*i+4], []byte{0xff, 0xff, 0xff, 0xff}) {
			return fmt.Errorf("%w: entry %d at %#x", ErrEntry, i, appStart+4*i)
		}
	}
	return nil
}

// parse decodes one record. Hex must be upper case: the loader reads a-f as garbage.
func parse(rec []byte) (byte, uint32, []byte, error) {
	if len(rec) < 4 || rec[0] != 'S' {
		return 0, 0, nil, fmt.Errorf("%w: %.8q", ErrRecord, rec)
	}
	for _, c := range rec[2:] {
		if !('0' <= c && c <= '9' || 'A' <= c && c <= 'F') {
			return 0, 0, nil, fmt.Errorf("%w: not upper-case hex: %q", ErrRecord, c)
		}
	}
	raw := make([]byte, hex.DecodedLen(len(rec)-2))
	if _, err := hex.Decode(raw, rec[2:]); err != nil {
		return 0, 0, nil, fmt.Errorf("%w: %v", ErrRecord, err)
	}
	if int(raw[0]) != len(raw)-1 {
		return 0, 0, nil, fmt.Errorf("%w: count %d, have %d bytes", ErrRecord, raw[0], len(raw)-1)
	}
	var sum byte
	for _, b := range raw {
		sum += b
	}
	if sum != 0xff {
		return 0, 0, nil, fmt.Errorf("%w: checksum", ErrRecord)
	}
	var n int // address bytes
	switch typ := rec[1]; typ {
	case '0', '1', '9':
		n = 2
	case '2', '8':
		n = 3
	case '3', '7':
		n = 4
	default:
		// The loader would take S4-S6 for the end of the image.
		return 0, 0, nil, fmt.Errorf("%w: type S%c", ErrRecord, typ)
	}
	if len(raw) < 1+n+1 {
		return 0, 0, nil, fmt.Errorf("%w: too short", ErrRecord)
	}
	var addr uint32
	for _, b := range raw[1 : 1+n] {
		addr = addr<<8 | uint32(b)
	}
	return rec[1], addr, raw[1+n : len(raw)-1], nil
}
