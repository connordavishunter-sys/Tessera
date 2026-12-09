;; hello: print a greeting through the runtime's output handle.
(module
  (import "env" "print" (func $print (param i32 i32)))
  (memory 1)
  (data (i32.const 16) "Hello from WebAssembly, sandboxed in kiln's wasm server!\n")
  (func (export "main")
    (call $print (i32.const 16) (i32.const 57))))
