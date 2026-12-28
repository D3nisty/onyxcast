/* libobs takes its vector types from SIMDe wherever the compiler isn't
 * Microsoft's. The bindings only need the types' layout, and are read for an
 * Intel Mac, whose compiler has them itself; so this stands in for SIMDe. */
#include <emmintrin.h>
