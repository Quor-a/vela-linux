.global main
.text
main:
  movi v1.16b, #0x20
  movi v5.16b, #0x20
  cmtst v6.16b, v1.16b, v5.16b
  umov w2, v6.b[0]
  cmp w2, #255
  b.ne bad1
  sxtl v7.8h, v6.8b
  umov w2, v7.h[0]
  cmp w2, #0xFF
  b.eq bad2
  sxtl2 v8.8h, v6.16b
  umov w2, v8.h[7]
  cmp w2, #0xFF
  b.eq bad3
  sxtl2 v0.4s, v7.8h
  umov w2, v0.s[1]
  cmp w2, #0
  b.eq bad4
  movi v4.4s, #1
  and v9.16b, v4.16b, v0.16b
  umov w2, v9.s[0]
  cmp w2, #1
  b.ne bad5
  ssubw v10.4s, v9.4s, v7.4h
  umov w2, v10.s[0]
  cmp w2, #2
  b.ne bad6
  ssubw2 v11.4s, v10.4s, v8.8h
  umov w2, v11.s[0]
  cmp w2, #3
  b.ne bad7
  movi v12.4s, #2
  addv s13, v12.4s
  fmov w2, s13
  cmp w2, #8
  b.ne bad8
  mov w0, #0
  ret
bad1:
  mov w0, #11
  ret
bad2:
  mov w0, #12
  ret
bad3:
  mov w0, #13
  ret
bad4:
  mov w0, #14
  ret
bad5:
  mov w0, #15
  ret
bad6:
  mov w0, #16
  ret
bad7:
  mov w0, #17
  ret
bad8:
  mov w0, #18
  ret
