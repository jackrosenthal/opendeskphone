/* Runtime for carmel-cc, compiled for msp430 so that int is 16 bits.
   Division and bit counting use loops so that the compiler's lowering of
   these functions does not call them again. */

typedef unsigned int u16;
typedef unsigned long u32;
typedef unsigned long long u64;
typedef int i16;
typedef long i32;
typedef long long i64;

#define UDIVMOD(T, BITS)                                             \
  static T udivmod##BITS(T n, T d, T *rem) {                         \
    T q = 0, r = 0;                                                  \
    for (i16 i = BITS - 1; i >= 0; i--) {                            \
      r = (r << 1) | ((n >> (BITS - 1)) & 1);                        \
      n <<= 1;                                                       \
      q <<= 1;                                                       \
      if (r >= d) {                                                  \
        r -= d;                                                      \
        q |= 1;                                                      \
      }                                                              \
    }                                                                \
    *rem = r;                                                        \
    return q;                                                        \
  }                                                                  \
  T __carmel_udiv##BITS(T n, T d) {                                  \
    T r;                                                             \
    return udivmod##BITS(n, d, &r);                                  \
  }                                                                  \
  T __carmel_urem##BITS(T n, T d) {                                  \
    T r;                                                             \
    udivmod##BITS(n, d, &r);                                         \
    return r;                                                        \
  }                                                                  \
  T __carmel_sdiv##BITS(T n, T d) {                                  \
    T sn = n >> (BITS - 1), sd = d >> (BITS - 1), r;                 \
    T q = udivmod##BITS(sn ? -n : n, sd ? -d : d, &r);               \
    return sn != sd ? -q : q;                                        \
  }                                                                  \
  T __carmel_srem##BITS(T n, T d) {                                  \
    T sn = n >> (BITS - 1), sd = d >> (BITS - 1), r;                 \
    udivmod##BITS(sn ? -n : n, sd ? -d : d, &r);                     \
    return sn ? -r : r;                                              \
  }

UDIVMOD(u16, 16)
UDIVMOD(u32, 32)
UDIVMOD(u64, 64)

#define BITS_OPS(T, BITS)                                            \
  u16 __carmel_ctpop##BITS(T x) {                                    \
    u16 n = 0;                                                       \
    for (; x; x &= x - 1) n++;                                       \
    return n;                                                        \
  }                                                                  \
  u16 __carmel_ctlz##BITS(T x) {                                     \
    u16 n = 0;                                                       \
    for (; n < BITS && !(x >> (BITS - 1)); x <<= 1) n++;             \
    return n;                                                        \
  }                                                                  \
  u16 __carmel_cttz##BITS(T x) {                                     \
    u16 n = 0;                                                       \
    for (; n < BITS && !(x & 1); x >>= 1) n++;                       \
    return n;                                                        \
  }                                                                  \
  T __carmel_bitreverse##BITS(T x) {                                 \
    T r = 0;                                                         \
    for (u16 i = 0; i < BITS; i++, x >>= 1) r = (r << 1) | (x & 1);  \
    return r;                                                        \
  }

BITS_OPS(u16, 16)
BITS_OPS(u32, 32)
BITS_OPS(u64, 64)

static u32 mul16x16(u16 a, u16 b) { return (u32)a * b; }

u64 __carmel_mul64(u64 a, u64 b) {
  u64 r = 0;
  for (u16 i = 0; i < 4; i++) {
    u16 ai = (u16)(a >> (16 * i));
    for (u16 j = 0; i + j < 4; j++)
      r += (u64)mul16x16(ai, (u16)(b >> (16 * j))) << (16 * (i + j));
  }
  return r;
}

u64 __carmel_shl64(u64 x, u16 n) {
  for (; n >= 16; n -= 16) x <<= 16;
  for (; n; n--) x <<= 1;
  return x;
}

u64 __carmel_lshr64(u64 x, u16 n) {
  for (; n >= 16; n -= 16) x >>= 16;
  for (; n; n--) x >>= 1;
  return x;
}

u64 __carmel_ashr64(u64 x, u16 n) {
  for (; n >= 16; n -= 16) x = (u64)((i64)x >> 16);
  for (; n; n--) x = (u64)((i64)x >> 1);
  return x;
}

/* Expanded by the compiler: one data word at a pointer, and a pointer as
   the number in its register.  A pointer is a word address, with bit 15
   set for the upper byte of the word. */
u16 __carmel_peek(const void *p);
void __carmel_poke(void *p, u16 v);
u16 __carmel_addr(const void *p);
void *__carmel_ptr(u16 a);

#define UPPER 0x8000u

/* Byte access through a pointer whose half of the word the compiler does
   not know. */
u16 __carmel_ldb(const void *p) {
  u16 a = __carmel_addr(p);
  u16 w = __carmel_peek(__carmel_ptr(a & ~UPPER));
  return a & UPPER ? w >> 8 : w & 0xff;
}

void __carmel_stb(void *p, u16 v) {
  u16 a = __carmel_addr(p);
  void *q = __carmel_ptr(a & ~UPPER);
  u16 w = __carmel_peek(q);
  __carmel_poke(q, a & UPPER ? (w & 0xff) | (v << 8) : (w & 0xff00) | (v & 0xff));
}

void *memcpy(void *dst, const void *src, u16 n) {
  u16 d = __carmel_addr(dst), s = __carmel_addr(src);
  if (!((d | s) & UPPER))
    for (; n >= 2; n -= 2) __carmel_poke(__carmel_ptr(d++), __carmel_peek(__carmel_ptr(s++)));
  unsigned char *dp = __carmel_ptr(d);
  const unsigned char *sp = __carmel_ptr(s);
  while (n--) *dp++ = *sp++;
  return dst;
}

void *memmove(void *dst, const void *src, u16 n) {
  unsigned char *d = dst;
  const unsigned char *s = src;
  if (d < s) return memcpy(dst, src, n);
  while (n--) d[n] = s[n];
  return dst;
}

void *memset(void *dst, i16 c, u16 n) {
  u16 d = __carmel_addr(dst);
  u16 fill = (u16)(c & 0xff) * 0x101;
  if (!(d & UPPER))
    for (; n >= 2; n -= 2) __carmel_poke(__carmel_ptr(d++), fill);
  unsigned char *dp = __carmel_ptr(d);
  while (n--) *dp++ = (unsigned char)c;
  return dst;
}

i16 memcmp(const void *a, const void *b, u16 n) {
  const unsigned char *x = a, *y = b;
  for (; n--; x++, y++)
    if (*x != *y) return *x < *y ? -1 : 1;
  return 0;
}

i16 bcmp(const void *a, const void *b, u16 n) { return memcmp(a, b, n); }
