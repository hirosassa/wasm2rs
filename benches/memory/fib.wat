;; Naive recursive Fibonacci, `run(n)`. Pure call overhead (no loops, no memory): the worst
;; case for a per-function-entry checkpoint such as `--fuel` or `--epoch`.
(module
  (memory 1) ;; gives the module an `Instance` so the off build has the same shape
  (func $fib (param $n i32) (result i32)
    (if (result i32) (i32.lt_s (local.get $n) (i32.const 2))
      (then (local.get $n))
      (else
        (i32.add
          (call $fib (i32.sub (local.get $n) (i32.const 1)))
          (call $fib (i32.sub (local.get $n) (i32.const 2)))))))
  (func (export "run") (param $n i32) (result i32)
    (call $fib (local.get $n))))
