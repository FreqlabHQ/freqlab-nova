#pragma once

#include <cstdint>
#include <atomic>

namespace ClapWrapper::detail::shared
{

template <typename T, uint32_t Q>
class fixedqueue
{
 public:
  inline void push(const T &val)
  {
    push(&val);
  }
  inline void push(const T *val)
  {
    _elements[_head] = *val;
    _head = (_head + 1) & _wrapMask;
  }
  // push() overwrites the oldest element when the queue is full, after which it reads as
  // empty; this leaves a full queue alone and says so
  inline bool tryPush(const T &val)
  {
    const uint32_t next = (_head + 1) & _wrapMask;
    if (next == _tail)
    {
      return false;
    }
    _elements[_head] = val;
    _head = next;
    return true;
  }
  inline bool pop(T &out)
  {
    if (_head == _tail)
    {
      return false;
    }
    out = _elements[_tail];
    _tail = (_tail + 1) & _wrapMask;
    return true;
  }

 private:
  // [Freqlab Nova] Not value-initialized: `= {}` zero-filled every slot when the owner was
  // constructed (the VST3/AU UI queue, 8192 events of about 56 bytes, so ~450 KiB of
  // dirty memory per instance before anything was queued). pop() only reads slots push()
  // wrote, so the slots never need an initial value.
  T _elements[Q];
  std::atomic_uint32_t _head = 0u;
  std::atomic_uint32_t _tail = 0u;

  static constexpr uint32_t _wrapMask = Q - 1;
  static_assert((Q & _wrapMask) == 0, "Q needs to be a multiple of 2");
};
}  // namespace ClapWrapper::detail::shared
