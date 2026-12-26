.global main
.extern printf
.text
main:
  stp x29, x30, [sp, #-96]!
  mov x29, sp
  // kinds buffer on stack: 64 bytes at sp+32
  add x20, sp, #32
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #8]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #16]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #24]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #32]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #40]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #48]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #56]
  // vec_count(kinds, 48)
  movi v3.4s, #0
  movi v5.16b, #0x20
  movi v4.4s, #1
  mov x0, x20
  mov x1, #48
1:
  ldr q1, [x0], #16
  cmtst v1.16b, v1.16b, v5.16b
  sxtl v2.8h, v1.8b
  sxtl2 v1.8h, v1.16b
  sxtl2 v0.4s, v2.8h
  and v0.16b, v4.16b, v0.16b
  ssubw v0.4s, v0.4s, v2.4h
  ssubw v0.4s, v0.4s, v1.4h
  ssubw2 v0.4s, v0.4s, v1.8h
  add v3.4s, v3.4s, v0.4s
  subs x1, x1, #16
  b.gt 1b
  addv s0, v3.4s
  fmov w2, s0
  // printf("n=48: %d\n", r)
  adrp x0, .Lfmt
  add x0, x0, :lo12:.Lfmt
  bl printf
  // zeros
  mov x1, #0
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #8]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #16]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #24]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #32]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #40]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #48]
  mov x1, #0x2020
  movk x1, #0x2020, lsl #16
  movk x1, #0x2020, lsl #32
  movk x1, #0x2020, lsl #48
  str x1, [x20, #56]
  movi v3.4s, #0
  mov x0, x20
  mov x1, #48
2:
  ldr q1, [x0], #16
  cmtst v1.16b, v1.16b, v5.16b
  sxtl v2.8h, v1.8b
  sxtl2 v1.8h, v1.16b
  sxtl2 v0.4s, v2.8h
  and v0.16b, v4.16b, v0.16b
  ssubw v0.4s, v0.4s, v2.4h
  ssubw v0.4s, v0.4s, v1.4h
  ssubw2 v0.4s, v0.4s, v1.8h
  add v3.4s, v3.4s, v0.4s
  subs x1, x1, #16
  b.gt 2b
  addv s0, v3.4s
  fmov w2, s0
  adrp x0, .Lfmt0
  add x0, x0, :lo12:.Lfmt0
  bl printf
  mov w0, #0
  ldp x29, x30, [sp], #96
  ret
.section .rodata
.Lfmt: .asciz "n=48: %d (expect 48)\n"
.Lfmt0: .asciz "zeros: %d (expect 0)\n"
