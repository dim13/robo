// Command memdump reads CC100 memory with the service peek command.
// The default range is the update loader, which main.mot does not contain.
package main

import (
	"flag"
	"fmt"
	"log"
	"os"
	"strconv"
	"strings"

	"github.com/dim13/robo"
	"github.com/dim13/robo/usb"
)

func main() {
	var (
		from = flag.Int("from", 0, "start address")
		n    = flag.Int("n", 0x4000, "number of bytes")
		out  = flag.String("o", "boot.bin", "output file")
	)
	flag.Parse()

	dev, err := usb.Open()
	if err != nil {
		log.Fatal(err)
	}
	defer dev.Close()

	robo.Send(dev, "FPGRFCC1") // service unlock, cleared by TT or power-off
	buf := make([]byte, *n)
	for i := range buf {
		addr := *from + i
		robo.Send(dev, "f", addr)
		ans, err := robo.Recv(dev)
		if err != nil {
			log.Fatal(fmt.Sprintf("peek %#x: ", addr), err)
		}
		v, err := strconv.Atoi(strings.TrimSpace(ans))
		if err != nil {
			log.Fatal(fmt.Sprintf("peek %#x: ", addr), err)
		}
		buf[i] = byte(v)
		if addr%0x400 == 0 {
			fmt.Fprintf(os.Stderr, "\r%#06x", addr)
		}
	}
	fmt.Fprintln(os.Stderr)
	if err := os.WriteFile(*out, buf, 0644); err != nil {
		log.Fatal("write: ", err)
	}
}
