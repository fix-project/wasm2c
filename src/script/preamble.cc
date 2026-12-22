unsigned int g_success_count;

void assert_true(bool cond, int line_no) {
  if (cond) {
    g_success_count++;
  } else {
    std::println(stderr, "error, failed assertion on {}", line_no);
  }
}

// custom C++ types for canonical and arithmetic NaNs
template<std::floating_point F> struct canonical_nan {};
template<std::floating_point F> struct arithmetic_nan {};

// bits with the sign cleared
uint32_t abs_bits(float x) { return std::bit_cast<uint32_t>(x) & 0x7fffffff; }
uint64_t abs_bits(double x) { return std::bit_cast<uint64_t>(x) & 0x7fffffffffffffff; }

// canonical NaN bits (sign = 0)
// 0 11...1 100...0
uint32_t canonical_bits(float) { return 0x7fc00000; }
uint64_t canonical_bits(double) { return 0x7ff8000000000000; }

// canonical NaN
// ? 11111111 10000000000000000000000
template<std::floating_point F>
bool operator==(canonical_nan<F>, F x) {
  return abs_bits(x) == canonical_bits(x);
}

// arithmetic NaN
// ? 11111111 1??????????????????????
template<std::floating_point F>
bool operator==(arithmetic_nan<F>, F x) {
  auto q = canonical_bits(x);
  return (abs_bits(x) & q) == q;
}

void assert_eq(auto x, auto y, int line_no) { assert_true(x == y, line_no); }

void assert_eq(float x, float y, int line_no) {
  assert_true(std::bit_cast<uint32_t>(x) == std::bit_cast<uint32_t>(y), line_no);
}

void assert_eq(double x, double y, int line_no) {
  assert_true(std::bit_cast<uint64_t>(x) == std::bit_cast<uint64_t>(y), line_no);
}
