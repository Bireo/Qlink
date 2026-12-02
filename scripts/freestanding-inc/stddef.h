/* Freestanding ISO C11 <stddef.h> shim for GCC when mingw-w64-headers are absent */
#ifndef _QLINK_STDDEF_H
#define _QLINK_STDDEF_H
typedef __SIZE_TYPE__ size_t;
typedef __PTRDIFF_TYPE__ ptrdiff_t;
#ifndef __cplusplus
typedef __WCHAR_TYPE__ wchar_t;
#endif
#ifndef NULL
#define NULL ((void *)0)
#endif
#define offsetof(type, member) __builtin_offsetof(type, member)
#endif
