;; Claude generated NaN test
;; for testing canonical and arithmetic NaNs

(module
  ;; canonical NaN: made from scratch, no NaN inputs
  (func (export "f32_zero_div") (result f32) (f32.div (f32.const 0) (f32.const 0)))
  (func (export "f32_sqrt_neg") (result f32) (f32.sqrt (f32.const -1)))
  (func (export "f64_zero_div") (result f64) (f64.div (f64.const 0) (f64.const 0)))

  ;; arithmetic NaN: an input NaN has a custom payload
  (func (export "f32_payload_add") (result f32) (f32.add (f32.const nan:0x200000) (f32.const 1)))
  (func (export "f64_payload_add") (result f64) (f64.add (f64.const nan:0x4000000000000) (f64.const 1)))
)

(assert_return (invoke "f32_zero_div") (f32.const nan:canonical))
(assert_return (invoke "f32_sqrt_neg") (f32.const nan:canonical))
(assert_return (invoke "f64_zero_div") (f64.const nan:canonical))
(assert_return (invoke "f32_payload_add") (f32.const nan:arithmetic))
(assert_return (invoke "f64_payload_add") (f64.const nan:arithmetic))
