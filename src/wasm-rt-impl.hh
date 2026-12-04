// guard page handling for wasm-rt.hh, inlined into generated headers
#ifndef W2CC_WASM_RT_IMPL_HH
#define W2CC_WASM_RT_IMPL_HH

#include <atomic>
#include <signal.h>
#include <sys/mman.h>
#if !defined( __OpenBSD__ )
#include <sys/ucontext.h>
#endif

#if defined( __APPLE__ ) && defined( __aarch64__ )
#include <mach/arm/thread_status.h>
#endif

namespace w2cc::detail {

inline constexpr uint64_t guard_reserve_size = ( uint64_t { 8 } << 30 ) + 65536;

// called by bridge after signal handler returns
[[noreturn]] inline void throw_out_of_bounds()
{ trap( trap_kind::out_of_bounds ); }

#if defined( __aarch64__ )
// leaf function don't push return address onto stack so x16 holds faulting PC + 1,
// x17 holds throw function, and cfi describes saved frame
[[gnu::naked]] inline void fault_trampoline()
{
  asm volatile( R"(
    .cfi_return_column 16     // caller return address in x16 instead of default x30
    sub sp, sp, #160        // allocate stack frame
    .cfi_def_cfa_offset 160   
    stp x29, x16, [sp]        // save x29 frame pointer and x16
    .cfi_offset 29, -160
    .cfi_offset 16, -152
    str x30, [sp, #16]        // save x30 link register
    .cfi_offset 30, -144
    mov x29, sp               // set up new frame pointer
    blr x17                   // branch to address in x17
    brk #0                    // unreachable
  )" );
}

#else

// faulting stack may need alignment before calling thrower
[[gnu::force_align_arg_pointer, gnu::noinline, gnu::used, noreturn]] inline void fault_trampoline()
{
  // keeps return address on stack so can throw directly
  void ( *call )() = throw_out_of_bounds;
  asm volatile( "" : "+r"( call ) );
  call();
  __builtin_trap();
}

#endif

inline void raise_trap( void* context )
{
  // unwinders subtract 1 from return addresses
#if defined( __aarch64__ )
  auto& state = static_cast<ucontext_t*>( context )->uc_mcontext->__ss;
  state.__x[16] = arm_thread_state64_get_pc( state ) + 1;
  state.__x[17] = reinterpret_cast<uintptr_t>( &throw_out_of_bounds );
  arm_thread_state64_set_pc_fptr( state, &fault_trampoline );
#else
  auto* state = static_cast<ucontext_t*>( context );
#if defined( __linux__ ) || defined( __sun )
  auto& pc = state->uc_mcontext.gregs[REG_RIP];
  auto& sp = state->uc_mcontext.gregs[REG_RSP];
#elif defined( __APPLE__ )
  auto& pc = state->uc_mcontext->__ss.__rip;
  auto& sp = state->uc_mcontext->__ss.__rsp;
#elif defined( __FreeBSD__ ) || defined( __DragonFly__ )
  auto& pc = state->uc_mcontext.mc_rip;
  auto& sp = state->uc_mcontext.mc_rsp;
#elif defined( __NetBSD__ )
  auto& pc = state->uc_mcontext.__gregs[_REG_RIP];
  auto& sp = state->uc_mcontext.__gregs[_REG_RSP];
#elif defined( __OpenBSD__ )
  auto& pc = state->sc_rip;
  auto& sp = state->sc_rsp;
#else
#error "unsupported x86-64 signal context"
#endif
  uintptr_t stack = static_cast<uintptr_t>( sp ) - sizeof( uintptr_t );
  *reinterpret_cast<uintptr_t*>( stack ) = static_cast<uintptr_t>( pc ) + 1;
  sp = static_cast<std::remove_cvref_t<decltype( sp )>>( stack );
  pc = static_cast<std::remove_cvref_t<decltype( pc )>>( reinterpret_cast<uintptr_t>( &fault_trampoline ) );
#endif
}

// jit shares one signal handler but each memory uses own trap callback
struct guard_region
{
  const uint8_t* base;
  void ( *raise_trap )( void* context );
  guard_region* next;
};

#ifdef W2CC_EXTERNAL_GUARD_HANDLER
// provided by jit runner
extern "C" void w2cc_guard_add( guard_region* region ) noexcept;
extern "C" void w2cc_guard_remove( guard_region* region ) noexcept;
#else

// don't access wasm memory while holding lock to prevent handler deadlock
inline std::atomic_flag guard_lock;
inline guard_region* guard_regions = nullptr;
inline bool guard_handler_installed = false;
inline struct sigaction previous_segv, previous_bus;

inline void lock_guards() noexcept
{
  while ( guard_lock.test_and_set( std::memory_order_acquire ) ) {}
}
inline void unlock_guards() noexcept
{ guard_lock.clear( std::memory_order_release ); }

inline void on_fault( int sig, siginfo_t* info, void* context )
{
  const auto address = reinterpret_cast<uintptr_t>( info->si_addr );
  void ( *raise )( void* ) = nullptr;
  lock_guards();
  for ( const guard_region* region = guard_regions; region != nullptr; region = region->next ) {
    // unsigned subtraction also rejects addresses below base
    if ( address - reinterpret_cast<uintptr_t>( region->base ) < guard_reserve_size ) {
      raise = region->raise_trap;
      break;
    }
  }
  unlock_guards();
  if ( raise != nullptr ) {
    raise( context );
    return;
  }

  // pass unrelated faults to the previous handler
  const struct sigaction& previous = sig == SIGSEGV ? previous_segv : previous_bus;
  if ( ( previous.sa_flags & SA_SIGINFO ) != 0 ) {
    previous.sa_sigaction( sig, info, context );
  } else if ( previous.sa_handler == SIG_DFL || previous.sa_handler == SIG_IGN ) {
    ::sigaction( sig, &previous, nullptr ); // retry under the old handler
  } else {
    previous.sa_handler( sig );
  }
}

// install the handler when the first memory is registered
extern "C" inline void w2cc_guard_add( guard_region* region ) noexcept
{
  lock_guards();
  if ( !guard_handler_installed ) {
    struct sigaction action {};
    action.sa_sigaction = on_fault;
    action.sa_flags = SA_SIGINFO;
    sigemptyset( &action.sa_mask );
    ::sigaction( SIGSEGV, &action, &previous_segv );
    ::sigaction( SIGBUS, &action, &previous_bus ); // macOS can report SIGBUS
    guard_handler_installed = true;
  }
  region->next = guard_regions;
  guard_regions = region;
  unlock_guards();
}

extern "C" inline void w2cc_guard_remove( guard_region* region ) noexcept
{
  lock_guards();
  for ( guard_region** link = &guard_regions; *link != nullptr; link = &( *link )->next ) {
    if ( *link == region ) {
      *link = region->next;
      break;
    }
  }
  unlock_guards();
}

#endif // W2CC_EXTERNAL_GUARD_HANDLER

} // namespace w2cc::detail

#endif // W2CC_WASM_RT_IMPL_HH
