// build in every trap mode at -O2. test leaf, non-leaf, inlined, and unused loads.
#include "wasm-rt.hh"
#include <cstdio>
#include <signal.h>

[[gnu::noinline]] uint32_t load( const w2cc::memory& memory, uint32_t address )
{ return memory.load<uint32_t>( address, 0 ); }

[[gnu::noinline]] uint32_t load_then_call( const w2cc::memory& memory, uint32_t address )
{ return memory.load<uint32_t>( address, 0 ) + load( memory, 0 ); }

struct cleanup
{
  volatile unsigned& count;
  ~cleanup() { count = count + 1; }
};

int main()
{
  w2cc::memory memory { 1, 1 };
  memory.store<uint32_t>( 0, 0, 42 );
  memory.store<float>( 4, 0, 1.25f );
  memory.store<double>( 8, 0, 2.5 );
  volatile unsigned cleaned = 0;
  sigset_t before {};
  if ( sigprocmask( SIG_BLOCK, nullptr, &before ) != 0 ) {
    return 1;
  }

  for ( unsigned i = 0; i < 1000; ++i ) {
    try {
      // the caller's destructor must run
      cleanup scope { cleaned };
      (void)w2cc::wasm_entry( [&] {
        switch ( i % 5 ) {
          case 0:
            return load( memory, 65536 );
          case 1:
            return load_then_call( memory, 65536 );
          case 2:
            return memory.load<uint32_t>( 65536, 0 );
          case 3:
            (void)memory.load<float>( 65536, 0 );
            return uint32_t { 0 };
          default:
            (void)memory.load<double>( 65536, 0 );
            return uint32_t { 0 };
        }
      } );
      return 1;
    } catch ( const w2cc::trap_error& e ) {
      if ( e.kind() != w2cc::trap_kind::out_of_bounds || cleaned != i + 1 ) {
        return 1;
      }
    }
    if ( w2cc::wasm_entry( [&] { return load( memory, 0 ); } ) != 42 || memory.load<float>( 4, 0 ) != 1.25f
         || memory.load<double>( 8, 0 ) != 2.5 ) {
      return 1;
    }
    // later faults must still reach the handler
    sigset_t after {};
    if ( sigprocmask( SIG_BLOCK, nullptr, &after ) != 0
         || sigismember( &before, SIGSEGV ) != sigismember( &after, SIGSEGV )
         || sigismember( &before, SIGBUS ) != sigismember( &after, SIGBUS ) ) {
      return 1;
    }
  }
  std::puts( "1000 traps caught; host cleanup and signal masks preserved" );
}
