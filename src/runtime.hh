// Can be replaced by compiling with -DW2C_RUNTIME="custom_runtime.hh"
#ifndef W2C_RUNTIME_HH
#define W2C_RUNTIME_HH

#ifdef W2C_RUNTIME
#include W2C_RUNTIME
#else

#include <bit>
#include <cmath>
#include <concepts>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <limits>
#include <new>
#include <span>
#include <stdexcept>
#include <type_traits>
#include <vector>

namespace w2c::runtime {
struct trap_error : std::runtime_error
{
  using std::runtime_error::runtime_error;
};

// wasm_rt_trap. TODO: use longjmp instead of C++ exceptions
[[noreturn]] inline void trap( const char* reason )
{ throw trap_error( reason ); }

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
  if ( std::isnan( truncated ) ) { return I { 0 }; }
  if ( truncated < lower ) { return std::numeric_limits<I>::min(); }
  if ( truncated >= upper ) { return std::numeric_limits<I>::max(); }
  return static_cast<I>( truncated );
}

template<std::floating_point F>
F quiet( F x )
{
  if ( std::isnan( x ) ) [[unlikely]] { return x + x; }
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

template<typename F>
F min( F a, F b )
{
  if ( std::isnan( a ) || std::isnan( b ) ) [[unlikely]] { return a + b; }
  return ( a < b || ( a == b && std::signbit( a ) ) ) ? a : b;
}

template<typename F>
F max( F a, F b )
{
  if ( std::isnan( a ) || std::isnan( b ) ) [[unlikely]] { return a + b; }
  return ( a > b || ( a == b && std::signbit( b ) ) ) ? a : b;
}

// Only bounds-checked. TODO: use guard pages
class memory
{
public:
  static constexpr uint64_t page_size = 65536;

  memory( uint64_t initial_pages, uint64_t max_pages ) : size_( initial_pages * page_size ), max_pages_( max_pages )
  {
    data_ = static_cast<uint8_t*>( std::calloc( size_, 1 ) );
    if ( data_ == nullptr && size_ != 0 ) {
      throw std::bad_alloc();
    }
  }

  ~memory() { std::free( data_ ); }

  // Prevent copying
  memory( const memory& ) = delete;
  memory& operator=( const memory& ) = delete;

  // memory.size
  uint32_t pages() const { return static_cast<uint32_t>( size_ / page_size ); }

  // memory.grow
  uint32_t grow( uint32_t delta )
  {
    uint32_t old_pages = pages();
    uint64_t new_pages = uint64_t { old_pages } + delta;
    if ( new_pages > max_pages_ ) {
      return static_cast<uint32_t>( -1 );
    }
    if ( delta ) {
      uint64_t new_size = new_pages * page_size;
      auto* new_data = static_cast<uint8_t*>( std::realloc( data_, new_size ) );
      if ( new_data == nullptr ) {
        return static_cast<uint32_t>( -1 );
      }
      std::memset( new_data + size_, 0, new_size - size_ );
      data_ = new_data;
      size_ = new_size;
    }
    return old_pages;
  }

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

  // copies data segment into memory
  void init( uint32_t offset, std::span<const uint8_t> data )
  {
    uint64_t start = checked( offset, 0, data.size() );
    if ( !data.empty() ) {
      std::memcpy( data_ + start, data.data(), data.size() );
    }
  }

private:
  uint64_t checked( uint32_t address, uint64_t offset, uint64_t size ) const
  {
    uint64_t start = uint64_t { address } + offset;
    if ( start + size > size_ ) [[unlikely]] {
      trap( "out of bounds memory access" );
    }
    return start;
  }

  uint8_t* data_;
  uint64_t size_;
  uint64_t max_pages_;
};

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
  explicit table( uint32_t size ) : elements_( size ) {}

  table( const table& ) = delete;
  table& operator=( const table& ) = delete;

  void init( uint32_t offset, void* instance, std::span<const function> functions )
  {
    if ( offset > elements_.size() || functions.size() > elements_.size() - offset ) [[unlikely]] {
      trap( "elements segment does not fit" );
    }
    for ( const auto& func : functions ) {
      elements_[offset++] = { func, instance };
    }
  }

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

} // namespace w2c::runtime

#endif // W2C_RUNTIME
#endif // W2C_RUNTIME_HH
