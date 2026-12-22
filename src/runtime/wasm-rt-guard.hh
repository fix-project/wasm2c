#pragma once

#include "wasm-rt.hh"

#include <cstdint>
#include <cstring>
#include <span>

namespace w2c::runtime {

// exceptions thrown from signal handler on memory faults are invisible to compiler
// volatile call prevents optimizing out caller catch blocks and guarantees ~stack_frame() runs
template<typename M, typename R, typename... Params>
R wrap_export( M* instance, R ( M::*function )( Params... ), Params... args )
{
  // restores remaining_stack if inner destructors were omitted
  stack_frame checkpoint;
  // local variable volatile pointer to member function to hide export from compiler
  R ( M::* volatile hidden )( Params... ) = function;
  return ( instance->*hidden )( args... );
}

class guarded_memory : public memory
{
public:
  // 8 GiB + extra page covers maximum address + constant offset + operation width
  static constexpr uint64_t reserve_size = ( uint64_t { 8 } << 30 ) + page_size;

  guarded_memory( uint64_t initial_pages, uint64_t max_pages );
  ~guarded_memory();

  // memory.grow
  uint32_t grow( uint32_t delta );

  // in guard mode without strict conformance, compiler-elided loads won't trap
  template<typename T>
  T load( uint32_t address, uint64_t offset ) const
  {
    T value;
    std::memcpy( &value, data_ + ( uint64_t { address } + offset ), sizeof( T ) );
    return value;
  }

  template<typename T>
  void store( uint32_t address, uint64_t offset, T value )
  { std::memcpy( data_ + ( uint64_t { address } + offset ), &value, sizeof( T ) ); }

private:
  // unprotect guard pages to enable read/write access
  bool commit( uint64_t start, uint64_t length );
};

// inherits from guarded_memory and uses inline assembly "compiler memory barriers" to prevent compiler reordering
// of memory operations for strict spec compliance
class strict_guarded_memory : public guarded_memory
{
public:
  using guarded_memory::guarded_memory;

  template<typename T>
  T load( uint32_t address, uint64_t offset ) const
  {
    asm volatile( "" ::: "memory" );
    T value = guarded_memory::load<T>( address, offset );
    asm volatile( "" : : "r"( value ) : "memory" );
    return value;
  }

  template<typename T>
  void store( uint32_t address, uint64_t offset, T value )
  {
    asm volatile( "" ::: "memory" );
    // partially out of bounds stores could modify the memory before trapping, which violates expected behavior from
    // the spec. Thus, we do a probing load first to check if the store is partially out of bounds before
    // potentially causing side effects
#if defined( __aarch64__ ) && !defined( __APPLE__ )
    T probe = guarded_memory::load<T>( address, offset );
    asm volatile( "" : : "r"( probe ) );
#endif
    guarded_memory::store( address, offset, value );
    asm volatile( "" ::: "memory" );
  }
};

}
