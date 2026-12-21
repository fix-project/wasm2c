#include "wasm-rt-guard.hh"

#include <csignal>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <new>
#include <sys/mman.h>
#include <sys/ucontext.h>

namespace w2c::runtime {

// unnamed namespace to keep guard pages trapping private
namespace {

[[noreturn]] void throw_out_of_bounds()
{ trap( "out of bounds memory access" ); }

#if defined( __linux__ )

void throw_from_fault( void* )
{ throw_out_of_bounds(); }

#elif defined( __APPLE__ ) && defined( __x86_64__ )

// ensure stack pointer alignment for bridge function jump to from signal handler
[[noreturn, gnu::force_align_arg_pointer]] void fault_bridge()
{ throw_out_of_bounds(); }

void throw_from_fault( void* context )
{
  // cast void* opaque pointer to access saved general registers
  auto& registers = static_cast<ucontext_t*>( context )->uc_mcontext->__ss;
  // manually push fault address onto stack by moving stack pointer down 8 bytes
  registers.__rsp -= sizeof( uint64_t );
  // libunwind subtracts 1 from return address because call instructions push address of next instruction.
  // we add one to manipulate this so that it lands exactly on the faulting instruction itself
  *reinterpret_cast<uint64_t*>( registers.__rsp ) = registers.__rip + 1;
  // redirect execution to fault_bridge() after returning from signal handler
  registers.__rip = reinterpret_cast<uint64_t>( &fault_bridge );
}

#elif defined( __APPLE__ ) && defined( __aarch64__ )

/*
  we use x16 and x17 as caller-saved intra-procedure-call scratch registers.
  functions with no calls can keep return addreses only in x30 register without pushing them onto the stack.
  when the signal handler returns, the fault_bridge manipulates the Call Frame Information (CFI)
  to think x16 holds the return address when it actually holds the faulting instruction address to not clobber x30.
*/

// no setup or teardown code required for assembly-only function
[[gnu::naked]] void fault_bridge()
{
  asm( R"(
    .cfi_return_column 16     // sets return address as being contained in x16 instead of default x30
    sub sp, sp, #144        // skips over 128-byte red zone and makes 16 byte space for x16 and x30 registers
    .cfi_def_cfa_offset 144   // sets the interrupted stack pointer as current pointer + 144
    stp x16, x30, [sp]        // store x16 and x30 at stack pointer
    .cfi_offset 16, -144      // where x16 is saved relative to interrupted stack pointer
    .cfi_offset 30, -136      // where x30 is saved relative to interrupted stack pointer
    blr x17                   // call throw_out_of_bounds()
    brk #0                    // shouldn't return here so unreachable
  )" );
}

// puts the faulting address in x16 and the throw_out_of_bounds() address in x17
void throw_from_fault( void* context )
{
  auto& registers = static_cast<ucontext_t*>( context )->uc_mcontext->__ss;
  registers.__x[16] = registers.__pc + 1;
  registers.__x[17] = reinterpret_cast<uint64_t>( &throw_out_of_bounds );
  registers.__pc = reinterpret_cast<uint64_t>( &fault_bridge );
}

#else
#error "guard pages need Linux, or macOS on x86-64 or arm64"
#endif

void on_fault( int signal_number, siginfo_t* info, void* context )
{
  // linux uses SEGV_ACCERR to denote protection faults
  const bool segv = signal_number == SIGSEGV && info->si_code == SEGV_ACCERR;
  // macOS uses BUS_ADRALN on arm64 and BUS_ADRERR in x86 to denote protection fault
  const bool bus = signal_number == SIGBUS && ( info->si_code == BUS_ADRALN || info->si_code == BUS_ADRERR );
  // pass on non page protection faults
  if ( !segv && !bus ) {
    std::signal( signal_number, SIG_DFL );
    return;
  }
  throw_from_fault( context );
}

// installs on_fault() as signal handler for guard page faults once across all threads
void install_guard_handler()
{
  static std::once_flag once;
  std::call_once( once, [] {
    struct sigaction action {};
    action.sa_sigaction = on_fault;
    // SA_SIGINFO passes on_fault()'s arguments and we may throw out from the handler without returning so
    // SA_NODEFER keeps signal unblocked when unwinding
    action.sa_flags = SA_SIGINFO | SA_NODEFER;
    // don't block other signals while in handler
    sigemptyset( &action.sa_mask );
    // signal for both linux and macos
    if ( sigaction( SIGSEGV, &action, nullptr ) != 0 || sigaction( SIGBUS, &action, nullptr ) != 0 ) {
      std::abort();
    }
  } );
}

}

guarded_memory::guarded_memory( uint64_t initial_pages, uint64_t max_pages ) : memory( initial_pages, max_pages )
{
  // reserve all possibly accessible memory with guard pages
  void* reserved = mmap( nullptr, reserve_size, PROT_NONE, MAP_PRIVATE | MAP_ANON, -1, 0 );
  if ( reserved == MAP_FAILED ) {
    throw std::bad_alloc();
  }
  data_ = static_cast<uint8_t*>( reserved );

  install_guard_handler();
  // commit initial pages
  if ( !commit( 0, size_ ) ) {
    munmap( data_, reserve_size );
    throw std::bad_alloc();
  }
}

guarded_memory::~guarded_memory()
{ munmap( data_, reserve_size ); }

uint32_t guarded_memory::grow( uint32_t delta )
{
  uint32_t old_pages = pages();
  uint64_t new_pages = uint64_t { old_pages } + delta;
  if ( new_pages > max_pages_ ) {
    return static_cast<uint32_t>( -1 );
  }
  uint64_t new_size = new_pages * page_size;

  // commit added pages
  if ( !commit( size_, new_size - size_ ) ) {
    return static_cast<uint32_t>( -1 );
  }
  size_ = new_size;
  return old_pages;
}

bool guarded_memory::commit( uint64_t start, uint64_t length )
{
  if ( !length ) {
    return true;
  }
  return 0 == mprotect( data_ + start, length, PROT_READ | PROT_WRITE );
}

}
