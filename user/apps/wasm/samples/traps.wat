;; traps: ways for a module to fail. Each stops the module with a trap; the
;; wasm server and everything else carry on.
(module
  (memory 1 2)
  ;; Read past the end of linear memory (one page, 64 KiB).
  (func (export "oob") (result i32)
    (i32.load (i32.const 65536)))
  (func (export "unreachable")
    unreachable)
  (func (export "div0") (param $x i32) (result i32)
    (i32.div_s (i32.const 1) (local.get $x)))
  ;; Never ends: the fuel runs out.
  (func (export "spin")
    (loop $l (br $l)))
  ;; Recurses forever: the call stack runs out.
  (func $deep (export "deep") (param $n i32) (result i32)
    (i32.add (call $deep (i32.add (local.get $n) (i32.const 1))) (i32.const 1)))
  ;; Memory may grow to its maximum (2 pages) and no further: returns the
  ;; old size, then -1.
  (func (export "grow") (result i32)
    (drop (memory.grow (i32.const 1)))
    (memory.grow (i32.const 1))))
