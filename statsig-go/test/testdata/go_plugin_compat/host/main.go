// Host program for go_plugin_compat_test.go. It loads the Statsig native
// library and opens a Go plugin in the order given by the first argument
// ("core-first" or "plugin-first"), then makes an FFI call to prove the SDK
// still works. It exits 0 only if every step succeeds.
package main

import (
	"fmt"
	"os"
	"plugin"

	statsig "github.com/statsig-io/statsig-go-core"
)

func loadCore() {
	if _, err := statsig.NewOptionsBuilder().Build(); err != nil {
		fmt.Println("options build failed:", err)
		os.Exit(1)
	}
	fmt.Println("core loaded")
}

func openPlugin(path string) {
	p, err := plugin.Open(path)
	if err != nil {
		fmt.Println("plugin.Open failed:", err)
		os.Exit(1)
	}
	sym, err := p.Lookup("Hello")
	if err != nil {
		fmt.Println("plugin.Lookup failed:", err)
		os.Exit(1)
	}
	hello, ok := sym.(func() string)
	if !ok || hello() != "hello from plugin" {
		fmt.Println("plugin returned an unexpected value")
		os.Exit(1)
	}
	fmt.Println("plugin opened")
}

func main() {
	if len(os.Args) != 3 {
		fmt.Println("usage: host <core-first|plugin-first> <plugin.so>")
		os.Exit(1)
	}

	switch os.Args[1] {
	case "core-first":
		loadCore()
		openPlugin(os.Args[2])
	case "plugin-first":
		openPlugin(os.Args[2])
		loadCore()
	default:
		fmt.Println("unknown order:", os.Args[1])
		os.Exit(1)
	}

	if _, err := statsig.NewUserBuilderWithUserID("a-user").Build(); err != nil {
		fmt.Println("user build failed:", err)
		os.Exit(1)
	}
	fmt.Println("ok")
}
