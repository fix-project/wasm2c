#pragma once

#include <bit>
#include <cmath>
#include <concepts>
#include <cstdint>
#include <cstring>
#include <limits>
#include <span>
#include <stdexcept>
#include <type_traits>
#include <vector>

namespace w2c::runtime {

struct trap_error : std::runtime_error
{
  using std::runtime_error::runtime_error;
  // to prevent compiler -Wweak-vtables warnings, defining the destructor out of line creates
  // a "key function" to anchor vtable and type_info in one object file
  // https://itanium-cxx-abi.github.io/cxx-abi/abi.html#vague-vtable
  ~trap_error() override;
};

[[noreturn]] void trap( const char* reason );

struct stack_exhaustion : std::runtime_error
{
  using std::runtime_error::runtime_error;
  ~stack_exhaustion() override;
};

class stack_frame
{
public:
  stack_frame() = default;

  explicit stack_frame( uint32_t locals )
  {
    const uint32_t cost = frame_cost + locals;
    if ( cost > previous_ ) [[unlikely]] {
      exhaust_stack();
    }
    remaining_stack_ = previous_ - cost;
  }

  ~stack_frame() { remaining_stack_ = previous_; }

  stack_frame( const stack_frame& ) = delete;
  stack_frame& operator=( const stack_frame& ) = delete;

private:
  static constexpr uint32_t frame_cost = 64;
  [[gnu::const]] static uint32_t& budget() noexcept;
  [[noreturn]] static void exhaust_stack();

  uint32_t& remaining_stack_ = budget();
  const uint32_t previous_ = remaining_stack_;
};

template<std::unsigned_integral U>
U div_u( U x, U y )
{
  if ( y == 0 ) [[unlikely]] {
    trap( "integer divide by zero" );
  }
  return x / y;
}

template<std::unsigned_integral U>
U div_s( U x, U y )
{
  using S = std::make_signed_t<U>;
  const auto a = std::bit_cast<S>( x );
  const auto b = std::bit_cast<S>( y );
  if ( b == 0 ) [[unlikely]] {
    trap( "integer divide by zero" );
  }
  if ( a == std::numeric_limits<S>::min() && b == -1 ) [[unlikely]] {
    trap( "integer overflow" );
  }
  return std::bit_cast<U>( a / b );
}

template<std::unsigned_integral U>
U rem_u( U x, U y )
{
  if ( y == 0 ) [[unlikely]] {
    trap( "integer divide by zero" );
  }
  return x % y;
}

template<std::unsigned_integral U>
U rem_s( U x, U y )
{
  using S = std::make_signed_t<U>;
  const auto a = std::bit_cast<S>( x );
  const auto b = std::bit_cast<S>( y );
  if ( b == 0 ) [[unlikely]] {
    trap( "integer divide by zero" );
  }
  // any integer % -1 is 0 in wasm but INT_MIN % -1 is undefined in C++
  if ( b == -1 ) {
    return 0;
  }
  return std::bit_cast<U>( a % b );
}

template<std::integral I, std::floating_point F>
I trunc( F value )
{
  const F lower = static_cast<F>( std::numeric_limits<I>::min() );
  const F upper = std::ldexp( F { 1 }, std::numeric_limits<I>::digits );
  const F truncated = std::trunc( value );
  if ( !( truncated >= lower && truncated < upper ) ) [[unlikely]] {
    trap( std::isnan( truncated ) ? "invalid conversion to integer" : "integer overflow" );
  }
  return static_cast<I>( truncated );
}

template<std::integral I, std::floating_point F>
I trunc_sat( F value )
{
  const F lower = static_cast<F>( std::numeric_limits<I>::min() );
  const F upper = std::ldexp( F { 1 }, std::numeric_limits<I>::digits );
  const F truncated = std::trunc( value );
  if ( std::isnan( truncated ) ) {
    return I { 0 };
  }
  if ( truncated < lower ) {
    return std::numeric_limits<I>::min();
  }
  if ( truncated >= upper ) {
    return std::numeric_limits<I>::max();
  }
  return static_cast<I>( truncated );
}

template<std::floating_point F>
F quiet( F x )
{
  if ( std::isnan( x ) ) [[unlikely]] {
    return x + x;
  }
  return x;
}

template<std::floating_point F>
F ceil( F x )
{ return quiet( std::ceil( x ) ); }

template<std::floating_point F>
F floor( F x )
{ return quiet( std::floor( x ) ); }

template<std::floating_point F>
F trunc( F x )
{ return quiet( std::trunc( x ) ); }

template<std::floating_point F>
F min( F a, F b )
{
  if ( std::isnan( a ) || std::isnan( b ) ) [[unlikely]] {
    return a + b;
  }
  return ( a < b || ( a == b && std::signbit( a ) ) ) ? a : b;
}

template<std::floating_point F>
F max( F a, F b )
{
  if ( std::isnan( a ) || std::isnan( b ) ) [[unlikely]] {
    return a + b;
  }
  return ( a > b || ( a == b && std::signbit( b ) ) ) ? a : b;
}

template<typename T>
concept FunctionType = std::is_function_v<T>;

// function types have unique addresses allowing pointer equality checks for type comparison
template<FunctionType F>
inline constexpr char signature {};

struct function
{
  const void* type; // signature address
  void ( *code )(); // function pointer of thunk wrapping function
};

struct funcref
{
  function func;
  void* instance; // type-erased module instance
};

template<auto>
struct thunk;

// have to wrap methods in thunk to erase instance type and get plain function pointer
template<typename M, typename R, typename... Params, R ( M::*method )( Params... )>
struct thunk<method>
{
  // cast instance back to original module type to call the method
  static R call( void* instance, Params... params )
  { return ( static_cast<M*>( instance )->*method )( params... ); }
};

class table
{
public:
  explicit table( uint32_t size );
  ~table();

  table( const table& ) = delete;
  table& operator=( const table& ) = delete;

  uint32_t size() const { return static_cast<uint32_t>( elements_.size() ); }

  void check_init( uint32_t offset, size_t size ) const;
  void init( uint32_t offset, void* instance, std::span<const function> functions );

  template<typename R, typename... Params>
  R call_indirect( uint32_t index, Params... params ) const
  {
    if ( index >= elements_.size() ) [[unlikely]] {
      trap( "undefined element" );
    }
    const funcref& callee = elements_[index];
    // also checks for uninitialized entries with null type
    if ( callee.func.type != &signature<R( Params... )> ) [[unlikely]] {
      trap( callee.func.type ? "indirect call type mismatch" : "uninitialized element" );
    }
    // signature matches so we can cast back to thunk's original function pointer type
    using call_type = R ( * )( void*, Params... );
    return reinterpret_cast<call_type>( callee.func.code )( callee.instance, params... );
  }

private:
  std::vector<funcref> elements_;
};

class memory
{
public:
  static constexpr uint64_t page_size = 65536;

  // Prevent copying
  memory( const memory& ) = delete;
  memory& operator=( const memory& ) = delete;

  // memory.size
  uint32_t pages() const { return static_cast<uint32_t>( size_ / page_size ); }

  // template over all load operations
  template<typename T>
  T load( uint32_t address, uint64_t offset ) const
  {
    T value;
    std::memcpy( &value, data_ + checked( address, offset, sizeof( T ) ), sizeof( T ) );
    return value;
  }

  // template over all store operations
  template<typename T>
  void store( uint32_t address, uint64_t offset, T value )
  { std::memcpy( data_ + checked( address, offset, sizeof( T ) ), &value, sizeof( T ) ); }

  void check_init( uint32_t offset, size_t size ) const;
  // copies data segment into memory
  void init( uint32_t offset, std::span<const uint8_t> data );

protected:
  memory( uint64_t initial_pages, uint64_t max_pages ) : size_( initial_pages * page_size ), max_pages_( max_pages )
  {}
  ~memory() = default;

  uint8_t* data_ = nullptr;
  uint64_t size_;
  uint64_t max_pages_;

private:
  uint64_t checked( uint32_t address, uint64_t offset, uint64_t size ) const
  {
    uint64_t start = uint64_t { address } + offset;
    if ( start + size > size_ ) [[unlikely]] {
      trap( "out of bounds memory access" );
    }
    return start;
  }
};

class bounds_checked_memory : public memory
{
public:
  bounds_checked_memory( uint64_t initial_pages, uint64_t max_pages );
  ~bounds_checked_memory();

  // memory.grow
  uint32_t grow( uint32_t delta );
};

} // namespace w2c::runtime
