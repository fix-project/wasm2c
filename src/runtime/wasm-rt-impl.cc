#include "wasm-rt.hh"

#include <cstdlib>
#include <cstring>
#include <new>

namespace w2c::runtime {

// create "key function" by defining destructor
trap_error::~trap_error() = default;

void trap( const char* reason )
{ throw trap_error( reason ); }

table::table( uint32_t size ) : elements_( size ) {}

table::~table() = default;

void table::init( uint32_t offset, void* instance, std::span<const function> functions )
{
  if ( offset > elements_.size() || functions.size() > elements_.size() - offset ) [[unlikely]] {
    trap( "elements segment does not fit" );
  }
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

void memory::init( uint32_t offset, std::span<const uint8_t> data )
{
  uint64_t start = checked( offset, 0, data.size() );
  if ( !data.empty() ) {
    std::memcpy( data_ + start, data.data(), data.size() );
  }
}

}
