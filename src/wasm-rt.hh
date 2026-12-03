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

#ifdef __APPLE__
#include <TargetConditionals.h>
#endif

// Only use guard pages where we test the signal-to-exception path.
#if defined( __linux__ ) && defined( __GNUC__ ) && ( defined( __x86_64__ ) || defined( __aarch64__ ) ) \
  && UINTPTR_MAX > 0xffffffff
#define W2CC_GUARD_PAGES 1
#elif defined( __APPLE__ ) && TARGET_OS_OSX && defined( __clang__ ) \
  && ( defined( __x86_64__ ) || ( defined( __aarch64__ ) && !defined( __arm64e__ ) ) )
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
  explicit trap_error( trap_kind kind ) noexcept : kind_( kind ) {}
  ~trap_error() override;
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

#if W2CC_GUARD_PAGES && defined( W2CC_EXTERNAL_GUARD_HANDLER )
// A JIT catch and the host's throw need the same trap_error type info.
// The destructor is only defined in the host, so the script uses its copy.
extern "C" [[noreturn]] void w2cc_throw_trap( trap_kind kind );
#else
inline trap_error::~trap_error() = default;

extern "C" [[noreturn]] inline void w2cc_throw_trap( trap_kind kind )
{ throw trap_error( kind ); }
#endif

[[noreturn]] inline void trap( trap_kind kind )
{ w2cc_throw_trap( kind ); }

// A guarded load can trap, but the compiler only sees a normal load and might
// remove the caller's catch. Hide the call target so it has to keep the catch.
template<typename F>
decltype(auto) wasm_entry( F f )
{
#if W2CC_GUARD_PAGES
  using result = decltype( f() );
  result ( *call )( F* ) = []( F* body ) -> result { return ( *body )(); };
  // The empty asm does nothing at runtime but hides the target from the compiler.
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

// Even an unused load has to fault. Passing its value to empty asm makes the
// compiler keep the load.
template<typename T>
void force_read( T value )
{ asm volatile( "" : : "r"( value ) ); }

}
#endif

class memory
{
public:
  static constexpr uint64_t page_size = 65536;

  memory( uint64_t initial_pages, uint64_t max_pages ) : size_( initial_pages * page_size ), max_pages_( max_pages )
  {
#if W2CC_GUARD_PAGES
    void* reserved = mmap( nullptr, detail::guard_reserve_size, PROT_NONE, MAP_PRIVATE | MAP_ANON, -1, 0 );
    if ( reserved == MAP_FAILED ) {
      throw std::bad_alloc();
    }
    data_ = static_cast<uint8_t*>( reserved );
    if ( !commit( 0, size_ ) ) {
      munmap( data_, detail::guard_reserve_size );
      throw std::bad_alloc();
    }
    detail::w2cc_install_guard_handler();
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

#endif

  uint8_t* data_ = nullptr;
  uint64_t size_;
  uint64_t max_pages_;
};

}

#endif // W2CC_RUNTIME
#endif // W2CC_WASM_RT_HH
