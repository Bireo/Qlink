/* Freestanding <assert.h> shim */
#ifndef _QLINK_ASSERT_H
#define _QLINK_ASSERT_H
#ifdef NDEBUG
#define assert(expr) ((void)0)
#else
#define assert(expr) do { if (!(expr)) __builtin_trap(); } while (0)
#endif
#ifndef static_assert
#define static_assert _Static_assert
#endif
#endif
