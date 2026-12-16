package statsig_go_core

import (
	"testing"

	"github.com/ebitengine/purego"
)

// The native library must stay out of the global symbol scope. See
// libraryLoadFlags and test/go_plugin_compat_test.go (STADXP-1249).
func TestLibraryLoadFlagsAreLocal(t *testing.T) {
	flags := libraryLoadFlags()

	if flags&purego.RTLD_GLOBAL != 0 {
		t.Errorf("library load flags %#x include RTLD_GLOBAL", flags)
	}
	if flags&purego.RTLD_LOCAL != purego.RTLD_LOCAL {
		t.Errorf("library load flags %#x do not include RTLD_LOCAL", flags)
	}
	if flags&purego.RTLD_NOW == 0 {
		t.Errorf("library load flags %#x do not include RTLD_NOW", flags)
	}
}
