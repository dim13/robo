// Command update writes a firmware image (main.mot) to a CC100 through its boot
// loader, as Graphtec's VerupEnglish.exe does.
//
// After the erase step the plotter has no application until the update
// completes. If it fails, power on with the standby key held for more than
// 5 s and run update again.
package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"log"
	"os"
	"strings"
	"time"

	"github.com/dim13/robo/usb"
)

var (
	ErrVersion = errors.New("no boot loader version")
	ErrErase   = errors.New("flash erase failed")
	ErrWrite   = errors.New("flash write failed")
	ErrSum     = errors.New("checksum error")
	ErrReply   = errors.New("unknown reply")
)

const chunk = 1024 // bytes per write, as the Windows updater

func main() {
	var (
		dry = flag.Bool("n", false, "check the image, do not touch the plotter")
	)
	flag.Usage = func() {
		fmt.Fprintf(flag.CommandLine.Output(), "usage: %s [-n] main.mot\n", os.Args[0])
		flag.PrintDefaults()
	}
	flag.Parse()
	if flag.NArg() != 1 {
		flag.Usage()
		os.Exit(2)
	}

	mot, err := os.ReadFile(flag.Arg(0))
	if err != nil {
		log.Fatal(err)
	}
	if err := check(mot); err != nil {
		log.Fatal(flag.Arg(0), ": ", err)
	}
	if *dry {
		return
	}

	dev, err := usb.Open()
	if err != nil {
		log.Fatal(err)
	}
	defer dev.Close()

	if err := update(dev, mot); err != nil {
		log.Fatal("update: ", err)
	}
	log.Print("done, switch the plotter off and on")
}

func update(dev *usb.Device, mot []byte) error {
	// The application hands over to the loader on ESC 01 in one packet; a
	// loader in update mode (key held at power-on) waits for exactly that.
	if _, err := dev.Write([]byte{0x1b, 0x01}); err != nil {
		return err
	}
	ver, err := read(dev, 9, 5*time.Second)
	if err != nil {
		return fmt.Errorf("%w: %v", ErrVersion, err)
	}
	if !strings.HasPrefix(string(ver), "V") {
		return fmt.Errorf("%w: %q", ErrVersion, ver)
	}
	log.Printf("boot loader %s", strings.TrimSpace(string(ver)))

	// From here on the application is gone; a wrong byte hangs the loader.
	if _, err := dev.Write([]byte("CC1VERUP")); err != nil {
		return err
	}
	r, err := read(dev, 1, 2*time.Minute)
	if err != nil {
		return fmt.Errorf("erase: %w", err)
	}
	if r[0] != 0 {
		return fmt.Errorf("%w: %d", ErrErase, r[0])
	}

	// No handshake: the loader stalls bulk OUT while it programs.
	for i := 0; i < len(mot); i += chunk {
		if _, err := dev.Write(mot[i:min(i+chunk, len(mot))]); err != nil {
			return fmt.Errorf("write at %d: %w", i, err)
		}
		fmt.Fprintf(os.Stderr, "\r%3d%%", 100*min(i+chunk, len(mot))/len(mot))
	}
	fmt.Fprintln(os.Stderr)

	r, err = read(dev, 1, time.Minute)
	if err != nil {
		return fmt.Errorf("result: %w", err)
	}
	switch r[0] {
	case 0:
		return nil
	case 2:
		return ErrWrite
	case 3:
		return ErrSum
	default:
		return fmt.Errorf("%w: %d", ErrReply, r[0])
	}
}

// read returns at least n bytes from bulk IN, or an error after d.
func read(dev *usb.Device, n int, d time.Duration) ([]byte, error) {
	ctx, cancel := context.WithTimeout(context.Background(), d)
	defer cancel()
	var buf []byte
	p := make([]byte, 64) // one full packet, so libusb does not overflow
	for len(buf) < n {
		m, err := dev.ReadContext(ctx, p)
		if err != nil {
			return buf, err
		}
		buf = append(buf, p[:m]...)
	}
	return buf, nil
}
