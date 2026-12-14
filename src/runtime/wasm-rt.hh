#pragma once

#include <cmath>
#include <concepts>
#include <cstdint>
#include <cstring>
#include <limits>
#include <span>
#include <stdexcept>

namespace w2cc {

struct trap_error : std::runtime_error
{
  using std::runtime_error::runtime_error;
  // to prevent compiler -Wweak-vtables warnings, defining the destructor out of line creates
  // a "key function" to anchor vtable and type_info in one object file
  // https://itanium-cxx-abi.github.io/cxx-abi/abi.html#vague-vtable
  ~trap_error() override;
};

[[noreturn]] void trap( const char* reason );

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

template<typename F>
F min( F a, F b )
{
  if ( std::isnan( a ) || std::isnan( b ) ) [[unlikely]] {
    return a + b;
  }
  return ( a < b || ( a == b && std::signbit( a ) ) ) ? a : b;
}

template<typename F>
F max( F a, F b )
{
  if ( std::isnan( a ) || std::isnan( b ) ) [[unlikely]] {
    return a + b;
  }
  return ( a > b || ( a == b && std::signbit( b ) ) ) ? a : b;
}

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

}
