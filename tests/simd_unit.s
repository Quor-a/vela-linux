.global main
.extern printf
.text
main:
  stp x29, x30, [sp, #-64]!
  mov x29, sp
  // buffer at sp+16..31: bytes 0x20*16
  movi v1.16b, #0x20
  // TEST cmtst
  movi v5.16b, #0x20
  cmtst v6.16b, v1.16b, v5.16b
  umov w2, v6.b[0]
  umov w3, v6.b[1]
  adrp x0, .Lf1
  add x0, x0, :lo12:.Lf1
  bl printf            // expect 255,255
  // TEST sxtl
  sxtl v7.8h, v6.8b
  umov w2, v7.h[0]
  umov w3, v7.h[1]
  adrp x0, .Lf2
  add x0, x0, :lo12:.Lf2
  bl printf            // expect 65535,65535
  // TEST sxtl2
  sxtl2 v8.8h, v6.16b
  umov w2, v8.h[0]
  adrp x0, .Lf3
  add x0, x0, :lo12:.Lf3
  bl printf            // expect 65535
  // TEST sxtl2 4s from 8h
  sxtl2 v0.4s, v7.8h
  umov w2, v0.s[0]
  adrp x0, .Lf4
  add x0, x0, :lo12:.Lf4
  bl printf            // expect 4294967295
  // TEST and v with movi v4.4s,#1
  movi v4.4s, #1
  and v9.16b, v4.16b, v0.16b
  umov w2, v9.s[0]
  adrp x0, .Lf5
  add x0, x0, :lo12:.Lf5
  bl printf            // expect 1
  // TEST ssubw: v9.4s(=1) - signext(v7.4h low: 0xFFFF -> -1) = 2
  ssubw v10.4s, v9.4s, v7.4h
  umov w2, v10.s[0]
  adrp x0, .Lf6
  add x0, x0, :lo12:.Lf6
  bl printf            // expect 2
  // TEST ssubw2: v10.4s - signext(v8.8h upper) = 2 - (-1) = 3
  ssubw2 v11.4s, v10.4s, v8.8h
  umov w2, v11.s[0]
  adrp x0, .Lf7
  add x0, x0, :lo12:.Lf7
  bl printf            // expect 3
  // TEST addv
  movi v12.4s, #2
  addv s13, v12.4s
  fmov w2, s13
  adrp x0, .Lf8
  add x0, x0, :lo12:.Lf8
  bl printf            // expect 8
  mov w0, #0
  ldp x29, x30, [sp], #64
  ret
.section .rodata
.Lf1: .asciz "cmtst b0=%u b1=%u (expect 255 255)\n"
.Lf2: .asciz "sxtl h0=%u h1=%u (expect 65535 65535)\n"
.Lf3: .asciz "sxtl2 h0=%u (expect 65535)\n"
.Lf4: .asciz "sxtl2_4s s0=%u (expect 4294967295)\n"
.Lf5: .asciz "and s0=%u (expect 1)\n"
.Lf6: .asciz "ssubw s0=%u (expect 2)\n"
.Lf7: .asciz "ssubw2 s0=%u (expect 3)\n"
.Lf8: .asciz "addv s0=%u (expect 8)\n"
