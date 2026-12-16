// A minimal standard Go plugin, built with -buildmode=plugin by
// go_plugin_compat_test.go.
package main

func Hello() string { return "hello from plugin" }

func main() {}
