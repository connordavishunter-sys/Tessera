;; primes: print the primes below n (default 100), one per line, with a
;; sieve of Eratosthenes in linear memory. Returns how many there were.
;; `wasm run primes 1000 | wc` counts them.
(module
  (import "env" "print" (func $print (param i32 i32)))
  (import "env" "print_i64" (func $print_i64 (param i64)))
  (memory 1)
  (data (i32.const 0) "\n")
  (global $count (mut i32) (i32.const 0))
  (func (export "main") (param $n i32) (result i32)
    (local $i i32) (local $j i32)
    (if (i32.eqz (local.get $n)) (then (local.set $n (i32.const 100))))
    ;; The sieve: byte i (from offset 16) is 1 once i is known composite.
    (if (i32.gt_u (local.get $n) (i32.const 65000)) (then (local.set $n (i32.const 65000))))
    (local.set $i (i32.const 2))
    (block $done
      (loop $outer
        (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
        (if (i32.eqz (i32.load8_u offset=16 (local.get $i)))
          (then
            (call $print_i64 (i64.extend_i32_u (local.get $i)))
            (call $print (i32.const 0) (i32.const 1))
            (global.set $count (i32.add (global.get $count) (i32.const 1)))
            (local.set $j (i32.mul (local.get $i) (local.get $i)))
            (block $marked
              (loop $mark
                (br_if $marked (i32.ge_u (local.get $j) (local.get $n)))
                (i32.store8 offset=16 (local.get $j) (i32.const 1))
                (local.set $j (i32.add (local.get $j) (local.get $i)))
                (br $mark)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $outer)))
    (global.get $count)))
