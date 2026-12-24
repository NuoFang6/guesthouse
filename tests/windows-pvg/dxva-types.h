// SPDX-License-Identifier: MIT
// Use the same public DXVA types as the Windows test program, from
// llvm-mingw's dxva.h. No Windows runtime or SDK needed on the Mac.
#include <stddef.h>
#include <stdint.h>
#define DEFINE_GUID(...)
#define DUMMYUNIONNAME
#define __C89_NAMELESS
#define __C89_NAMELESSSTRUCTNAME
#define __C89_NAMELESSUNIONNAME
#define DUMMYSTRUCTNAME
typedef uint8_t BYTE, UCHAR;
typedef int8_t CHAR;
typedef uint16_t USHORT, WORD, UINT16;
typedef int16_t SHORT;
typedef uint32_t UINT, DWORD, UINT32;
typedef int32_t INT;
#include <dxva.h>
