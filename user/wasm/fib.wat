;; fib: the n-th Fibonacci number, recursively (so it makes ~fib(n) calls).
;; `wasm run fib 20` returns 6765.
(module
  (func $fib (param $n i32) (result i64)
    (if (result i64) (i32.lt_u (local.get $n) (i32.const 2))
      (then (i64.extend_i32_u (local.get $n)))
      (else
        (i64.add
          (call $fib (i32.sub (local.get $n) (i32.const 1)))
          (call $fib (i32.sub (local.get $n) (i32.const 2)))))))
  (func (export "main") (param $n i32) (result i64)
    (call $fib (local.get $n))))
