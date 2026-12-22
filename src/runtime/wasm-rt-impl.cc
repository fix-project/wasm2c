#include "wasm-rt.hh"

#include <cstdlib>
#include <cstring>
#include <new>

namespace w2c::runtime {

// create "key function" by defining destructor
trap_error::~trap_error() = default;

void trap( const char* reason )
{ throw trap_error( reason ); }

stack_exhaustion::~stack_exhaustion() = default;

uint32_t& stack_frame::budget() noexcept
{
  static thread_local uint32_t remaining_stack = 1024 * frame_cost;
  return remaining_stack;
}

void stack_frame::exhaust_stack()
{ throw stack_exhaustion( "call stack exhausted" ); }

table::table( uint32_t size ) : elements_( size ) {}

table::~table() = default;

void table::check_init( uint32_t offset, size_t size ) const
{
  if ( offset > elements_.size() || size > elements_.size() - offset ) [[unlikely]] {
    trap( "elements segment does not fit" );
  }
}

void table::init( uint32_t offset, void* instance, std::span<const function> functions )
{
  check_init( offset, functions.size() );
  for ( const auto& func : functions ) {
    elements_[offset++] = { func, instance };
  }
}

bounds_checked_memory::bounds_checked_memory( uint64_t initial_pages, uint64_t max_pages )
  : memory( initial_pages, max_pages )
{
  data_ = static_cast<uint8_t*>( std::calloc( size_, 1 ) );
  if ( data_ == nullptr && size_ != 0 ) {
    throw std::bad_alloc();
  }
}

bounds_checked_memory::~bounds_checked_memory()
{ std::free( data_ ); }

uint32_t bounds_checked_memory::grow( uint32_t delta )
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

void memory::check_init( uint32_t offset, size_t size ) const
{
  if ( uint64_t { offset } + size > size_ ) [[unlikely]] {
    trap( "data segment does not fit" );
  }
}

void memory::init( uint32_t offset, std::span<const uint8_t> data )
{
  check_init( offset, data.size() );
  if ( !data.empty() ) {
    std::memcpy( data_ + offset, data.data(), data.size() );
  }
}

}
