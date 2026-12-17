//go:build linux && cgo

package test

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

// Regression test for STADXP-1249. With the native library opened
// RTLD_GLOBAL, a Go plugin opened after the SDK crashed inside dlopen with
// SIGSEGV on Alpine/musl. The host runs as a separate process so a crash
// fails this test instead of killing the test binary.
//
// The crash only reproduces where the C toolchain registers EH frames from
// startup code and the native library depends on libgcc_s (Alpine). On other
// platforms this still checks that the SDK and Go plugins coexist.
func TestGoPluginCompat(t *testing.T) {
	goBin, err := exec.LookPath("go")
	if err != nil {
		t.Skip("go toolchain not found on PATH")
	}

	dir := t.TempDir()
	pluginPath := filepath.Join(dir, "plugin.so")
	hostPath := filepath.Join(dir, "host")

	build := func(args ...string) ([]byte, error) {
		cmd := exec.Command(goBin, append([]string{"build"}, args...)...)
		cmd.Env = append(os.Environ(), "CGO_ENABLED=1")
		return cmd.CombinedOutput()
	}

	if out, err := build("-buildmode=plugin", "-o", pluginPath, "./testdata/go_plugin_compat/plugin"); err != nil {
		// Plugins need a working C linker, which a developer machine may lack.
		if os.Getenv("CI") == "" {
			t.Skipf("could not build Go plugin: %v\n%s", err, out)
		}
		t.Fatalf("could not build Go plugin: %v\n%s", err, out)
	}
	if out, err := build("-o", hostPath, "./testdata/go_plugin_compat/host"); err != nil {
		t.Fatalf("could not build host: %v\n%s", err, out)
	}

	for _, order := range []string{"core-first", "plugin-first"} {
		t.Run(order, func(t *testing.T) {
			cmd := exec.Command(hostPath, order, pluginPath)
			cmd.Env = append(os.Environ(), "GOTRACEBACK=system")
			out, err := cmd.CombinedOutput()
			if err != nil {
				t.Fatalf("host exited with %v\n%s", err, out)
			}
			if !strings.HasSuffix(strings.TrimSpace(string(out)), "ok") {
				t.Fatalf("host did not report success\n%s", out)
			}
		})
	}
}
