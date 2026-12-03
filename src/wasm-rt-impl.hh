#ifndef W2CC_WASM_RT_IMPL_HH
#define W2CC_WASM_RT_IMPL_HH

#include <signal.h>
#include <sys/mman.h>
#include <sys/ucontext.h>

#if defined( __APPLE__ ) && defined( __aarch64__ )
#include <mach/arm/thread_status.h>
#endif

namespace w2cc::detail {

// A wasm32 address plus its offset can reach almost 8 GiB. One extra Wasm page
// keeps an access near the end inside the reservation.
inline constexpr uint64_t guard_reserve_size = ( uint64_t { 8 } << 30 ) + 65536;

// JIT scripts call the host's installer because the handler must outlive them.
extern "C" void w2cc_install_guard_handler();

#ifndef W2CC_EXTERNAL_GUARD_HANDLER

[[noreturn]] inline void throw_out_of_bounds()
{ trap( trap_kind::out_of_bounds ); }

#if defined( __linux__ )

// On Linux the unwinder can go through the kernel's signal frame, so we can
// throw from the handler without changing the saved registers.
inline void throw_from_fault( void* )
{ throw_out_of_bounds(); }

#elif defined( __x86_64__ )

// On macOS x86-64, resume here as if the faulting load had called this bridge.
// The stack might not be aligned at the fault, so realign it before throwing.
[[gnu::force_align_arg_pointer]] inline void fault_bridge()
{ throw_out_of_bounds(); }

inline void throw_from_fault( void* context )
{
  auto& regs = static_cast<ucontext_t*>( context )->uc_mcontext->__ss;
  // The unwinder subtracts one from return addresses. Push PC + 1 so it
  // looks up the faulting instruction.
  regs.__rsp -= sizeof( uint64_t );
  *reinterpret_cast<uint64_t*>( regs.__rsp ) = regs.__rip + 1;
  regs.__rip = reinterpret_cast<uint64_t>( &fault_bridge );
}

#else
// For arm64 macos, a leaf function might still hold its caller's return address in x30. Calling
// the thrower overwrites x30, so keep the fake return address in x16 to prevent that. x16 and x17
// are intra-procedure-call scratch registers w16 and w17) that can be clobbered across function calls and stubs.
// Many dynamic linkers use it for the same purpose

[[gnu::naked]] inline void fault_bridge()
{
  asm volatile( R"(
    .cfi_return_column 16   // tell the unwinder this frame's return address is in x16, not x30
    sub sp, sp, #144      // skip the 128-byte red zone the ABI has plus 16 bytes for two saves
    .cfi_def_cfa_offset 144 // tell the unwinder the interrupted stack pointer is SP + 144
    stp x16, x30, [sp]      // save the fake return address and the interrupted x30
    .cfi_offset 16, -144    // tell the unwinder x16 is saved at interrupted SP - 144
    .cfi_offset 30, -136    // tell the unwinder x30 is saved at interrupted SP - 136
    blr x17                 // call the thrower and replace x30 after we saved it
    brk #0                  // stop if it ever returns (should be unreachable)
  )" );
}

inline void throw_from_fault( void* context )
{
  auto& regs = static_cast<ucontext_t*>( context )->uc_mcontext->__ss;
  // The unwinder subtracts one from return addresses. PC + 1 makes it look
  // up the faulting instruction.
  regs.__x[16] = arm_thread_state64_get_pc( regs ) + 1;
  regs.__x[17] = reinterpret_cast<uint64_t>( &throw_out_of_bounds );
  arm_thread_state64_set_pc_fptr( regs, &fault_bridge );
}

#endif

inline void on_fault( int sig, siginfo_t* info, void* context )
{
  // Guard pages cause protection faults. macOS can report them as SIGBUS.
  // We don't check the address, so other protection faults become OOB too.
  if ( ( sig == SIGSEGV && info->si_code == SEGV_ACCERR )
       || ( sig == SIGBUS && ( info->si_code == BUS_ADRALN || info->si_code == BUS_ADRERR ) ) ) {
    throw_from_fault( context );
    return;
  }

  std::abort();
}

extern "C" inline void w2cc_install_guard_handler()
{
  // There is one signal handler for the process, even when many threads run.
  static const bool installed = [] {
    struct sigaction action {};
    action.sa_sigaction = on_fault;
    // On Linux we throw out of the handler, so the kernel never restores the
    // signal mask. SA_NODEFER keeps this signal unblocked in the first place.
    action.sa_flags = SA_SIGINFO | SA_NODEFER;
    sigemptyset( &action.sa_mask );
    if ( sigaction( SIGSEGV, &action, nullptr ) != 0 || sigaction( SIGBUS, &action, nullptr ) != 0 ) {
      std::abort();
    }
    return true;
  }();
  (void)installed;
}

#endif

}

#endif
