// Can be replaced by compiling with -DW2CC_RUNTIME="custom-wasm-rt.hh"
#ifndef W2CC_WASM_RT_HH
#define W2CC_WASM_RT_HH

#ifdef W2CC_RUNTIME
#include W2CC_RUNTIME
#else

#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <new>
#include <span>
#include <type_traits>

#ifdef __APPLE__
#include <TargetConditionals.h>
#endif

// guard pages supported in x86-64 POSIX or macOS arm64
#if UINTPTR_MAX > 0xffffffff && ( defined( __GNUC__ ) || defined( __clang__ ) )                                    \
  && ( ( defined( __x86_64__ ) && ( defined( __unix__ ) || ( defined( __APPLE__ ) && TARGET_OS_OSX ) ) )           \
       || ( defined( __APPLE__ ) && TARGET_OS_OSX && defined( __aarch64__ ) && defined( __clang__ )                \
            && !defined( __arm64e__ ) ) )
#define W2CC_GUARD_PAGES 1
#else
#define W2CC_GUARD_PAGES 0
#endif

namespace w2cc {

enum class trap_kind : int
{
  out_of_bounds,
};

class trap_error : public std::exception
{
public:
  // traps reach callers of exports as w2cc::trap_error
  explicit trap_error( trap_kind kind ) noexcept : kind_( kind ) {}
  trap_kind kind() const noexcept { return kind_; }

  const char* what() const noexcept override
  {
    switch ( kind_ ) {
      case trap_kind::out_of_bounds:
        return "out of bounds memory access";
    }
    return "unknown trap";
  }

private:
  trap_kind kind_;
};

[[noreturn]] inline void trap( trap_kind kind )
{ throw trap_error( kind ); }

// hide the generated call so callers keep their catch
template<typename F>
auto wasm_entry( F f ) -> decltype( f() )
{
#if W2CC_GUARD_PAGES
  using result = decltype( f() );
  result ( *call )( void* ) = []( void* closure ) -> result { return ( *static_cast<F*>( closure ) )(); };
  asm volatile( "" : "+r"( call ) );
  return call( &f );
#else
  return f();
#endif
}

}

#if W2CC_GUARD_PAGES
#include "wasm-rt-impl.hh"
#endif

namespace w2cc {

#if W2CC_GUARD_PAGES
namespace detail {

#if defined( __x86_64__ )
#define W2CC_FORCE_READ_FLOAT_CONSTRAINT "x"
#else
#define W2CC_FORCE_READ_FLOAT_CONSTRAINT "w"
#endif

template<typename T>
void force_read( T value )
{
  if constexpr ( std::is_floating_point_v<T> ) {
    asm volatile( "" : : W2CC_FORCE_READ_FLOAT_CONSTRAINT( value ) );
  } else {
    asm volatile( "" : : "r"( value ) );
  }
}

#undef W2CC_FORCE_READ_FLOAT_CONSTRAINT

}
#endif

class memory
{
public:
  static constexpr uint64_t page_size = 65536;

  memory( uint64_t initial_pages, uint64_t max_pages ) : size_( initial_pages * page_size ), max_pages_( max_pages )
  {
#if W2CC_GUARD_PAGES
    // reserve 8 GiB
    void* reserved = mmap( nullptr, detail::guard_reserve_size, PROT_NONE, MAP_PRIVATE | MAP_ANON, -1, 0 );
    if ( reserved == MAP_FAILED ) {
      throw std::bad_alloc();
    }
    data_ = static_cast<uint8_t*>( reserved );
    // commit initial pages
    if ( !commit( 0, size_ ) ) {
      munmap( data_, detail::guard_reserve_size );
      throw std::bad_alloc();
    }
    region_.base = data_;
    detail::w2cc_guard_add( &region_ );
#else
    data_ = static_cast<uint8_t*>( std::calloc( size_, 1 ) );
    if ( data_ == nullptr && size_ != 0 ) {
      throw std::bad_alloc();
    }
#endif
  }

  ~memory()
  {
#if W2CC_GUARD_PAGES
    detail::w2cc_guard_remove( &region_ );
    munmap( data_, detail::guard_reserve_size );
#else
    std::free( data_ );
#endif
  }

  // prevent copying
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
#if W2CC_GUARD_PAGES
      // commit added pages in place
      if ( !commit( size_, new_size - size_ ) ) {
        return static_cast<uint32_t>( -1 );
      }
#else
      auto* new_data = static_cast<uint8_t*>( std::realloc( data_, new_size ) );
      if ( new_data == nullptr ) {
        return static_cast<uint32_t>( -1 );
      }
      std::memset( new_data + size_, 0, new_size - size_ );
      data_ = new_data;
#endif
      size_ = new_size;
    }
    return old_pages;
  }

  // template data type over all load operations
  template<typename T>
  T load( uint32_t address, uint64_t offset ) const
  {
    T value;
    std::memcpy( &value, data_ + index( address, offset, sizeof( T ) ), sizeof( T ) );
#if W2CC_GUARD_PAGES
    // keep unused loads
    detail::force_read( value );
#endif
    return value;
  }

  // template data type over all store operations
  template<typename T>
  void store( uint32_t address, uint64_t offset, T value )
  { std::memcpy( data_ + index( address, offset, sizeof( T ) ), &value, sizeof( T ) ); }

  // copy data segments in during initialization
  void init( uint32_t offset, std::span<const uint8_t> data )
  {
    uint64_t start = checked( offset, 0, data.size() );
    if ( !data.empty() ) {
      std::memcpy( data_ + start, data.data(), data.size() );
    }
  }

private:
  uint64_t index( uint32_t address, uint64_t offset, [[maybe_unused]] uint64_t size ) const
  {
#if W2CC_GUARD_PAGES
    return uint64_t { address } + offset;
#else
    return checked( address, offset, size );
#endif
  }

  uint64_t checked( uint32_t address, uint64_t offset, uint64_t size ) const
  {
    uint64_t start = uint64_t { address } + offset;
    if ( start + size > size_ ) [[unlikely]] {
      trap( trap_kind::out_of_bounds );
    }
    return start;
  }

#if W2CC_GUARD_PAGES
  bool commit( uint64_t start, uint64_t length )
  {
    if ( !length ) {
      return true;
    }
    return 0 == mprotect( data_ + start, length, PROT_READ | PROT_WRITE );
  }

  // let the signal handler find this memory
  detail::guard_region region_ { nullptr, detail::raise_trap, nullptr };
#endif

  uint8_t* data_ = nullptr;
  uint64_t size_;
  uint64_t max_pages_;
};

}

#endif // W2CC_RUNTIME
#endif // W2CC_WASM_RT_HH
