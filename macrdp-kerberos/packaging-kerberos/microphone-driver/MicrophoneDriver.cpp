#include <AudioDriverKit/AudioDriverKit.h>
#include <DriverKit/DriverKit.h>
#include <DriverKit/IOBufferMemoryDescriptor.h>
#include <DriverKit/IOTimerDispatchSource.h>
#include <DriverKit/OSSharedPtr.h>
#include <time.h>
#include "MicrophoneDriver.h"
#include "MicrophoneFeed.h"

/// The ring Core Audio reads from; the device's clock is stamped each time it wraps.
static const uint32_t kPeriod = 16384;
static const size_t kFrameSize = MicrophoneFeed::kChannels * sizeof(float);

struct MicrophoneDriver_IVars {
    OSSharedPtr<IOUserAudioDevice> device;
    OSSharedPtr<IOUserAudioStream> stream;
    OSSharedPtr<IOBufferMemoryDescriptor> memory;
    OSSharedPtr<IOTimerDispatchSource> timer;
    OSSharedPtr<OSAction> tick;
    float * ring;
    IOLock * lock; // guards `feed`
    MicrophoneFeed * feed;
    double ticksPerPeriod;
    uint64_t started;
    uint64_t periods;
};

bool MicrophoneDriver::init()
{
    if (!super::init()) {
        return false;
    }
    ivars = IONewZero(MicrophoneDriver_IVars, 1);
    if (ivars == nullptr) {
        return false;
    }
    ivars->lock = IOLockAlloc();
    ivars->feed = new MicrophoneFeed;
    return ivars->lock != nullptr && ivars->feed != nullptr;
}

void MicrophoneDriver::free()
{
    if (ivars != nullptr) {
        ivars->device.reset();
        ivars->stream.reset();
        ivars->memory.reset();
        ivars->timer.reset();
        ivars->tick.reset();
        delete ivars->feed;
        if (ivars->lock != nullptr) {
            IOLockFree(ivars->lock);
        }
    }
    IOSafeDeleteNULL(ivars, MicrophoneDriver_IVars, 1);
    super::free();
}

static kern_return_t addMicrophone(MicrophoneDriver * driver, MicrophoneDriver_IVars * ivars)
{
    auto uid = OSSharedPtr(OSString::withCString("macrdp-microphone"), OSNoRetain);
    auto model = OSSharedPtr(OSString::withCString("macrdp-microphone-model"), OSNoRetain);
    auto maker = OSSharedPtr(OSString::withCString("macrdp"), OSNoRetain);
    auto name = OSSharedPtr(OSString::withCString("macrdp Microphone"), OSNoRetain);
    ivars->device = IOUserAudioDevice::Create(driver, false, uid.get(), model.get(), maker.get(), kPeriod);
    if (!ivars->device) {
        return kIOReturnNoMemory;
    }
    IOBufferMemoryDescriptor * memory = nullptr;
    kern_return_t result = IOBufferMemoryDescriptor::Create(kIOMemoryDirectionInOut, kPeriod * kFrameSize, 0, &memory);
    if (result != kIOReturnSuccess) {
        return result;
    }
    ivars->memory = OSSharedPtr(memory, OSNoRetain);
    IOAddressSegment range = {};
    result = memory->GetAddressRange(&range);
    if (result != kIOReturnSuccess) {
        return result;
    }
    ivars->ring = reinterpret_cast<float *>(range.address);
    memset(ivars->ring, 0, kPeriod * kFrameSize);
    ivars->stream = IOUserAudioStream::Create(driver, IOUserAudioStreamDirection::Input, memory);
    if (!ivars->stream) {
        return kIOReturnNoMemory;
    }

    double rate = MicrophoneFeed::kRate;
    IOUserAudioStreamBasicDescription format = {
        rate,
        IOUserAudioFormatID::LinearPCM,
        static_cast<IOUserAudioFormatFlags>(static_cast<uint32_t>(IOUserAudioFormatFlags::FormatFlagIsFloat) |
                                            static_cast<uint32_t>(IOUserAudioFormatFlags::FormatFlagsNativeEndian) |
                                            static_cast<uint32_t>(IOUserAudioFormatFlags::FormatFlagIsPacked)),
        kFrameSize, 1, kFrameSize, MicrophoneFeed::kChannels, 8 * sizeof(float), 0,
    };
    ivars->stream->SetName(name.get());
    ivars->stream->SetTerminalType(IOUserAudioStreamTerminalType::Microphone);
    ivars->device->SetName(name.get());
    ivars->device->SetAvailableSampleRates(&rate, 1);
    ivars->device->SetSampleRate(rate);
    ivars->device->SetCanBeDefaultInputDevice(true);
    ivars->device->SetCanBeDefaultOutputDevice(false);
    ivars->device->SetCanBeDefaultSystemOutputDevice(false);
    if ((result = ivars->stream->SetAvailableStreamFormats(&format, 1)) != kIOReturnSuccess ||
        (result = ivars->stream->SetCurrentStreamFormat(&format)) != kIOReturnSuccess ||
        (result = ivars->device->AddStream(ivars->stream.get())) != kIOReturnSuccess) {
        return result;
    }

    // Runs on Core Audio's realtime thread. The lock is only ever held to copy a few milliseconds of sound.
    result = ivars->device->SetIOOperationHandler(^kern_return_t(IOUserAudioObjectID, IOUserAudioIOOperation operation,
                                                                 uint32_t frames, uint64_t time, uint64_t) {
        if (operation == IOUserAudioIOOperationBeginRead && frames <= kPeriod) {
            IOLockLock(ivars->lock);
            ivars->feed->read(time, frames, ivars->ring, kPeriod);
            IOLockUnlock(ivars->lock);
        }
        return kIOReturnSuccess;
    });
    return result == kIOReturnSuccess ? driver->AddObject(ivars->device.get()) : result;
}

kern_return_t IMPL(MicrophoneDriver, Start)
{
    kern_return_t result = Start(provider, SUPERDISPATCH);
    if (result != kIOReturnSuccess) {
        return result;
    }
    mach_timebase_info_data_t timebase = {};
    mach_timebase_info(&timebase);
    ivars->ticksPerPeriod = 1e9 * kPeriod / MicrophoneFeed::kRate * timebase.denom / timebase.numer;

    IOTimerDispatchSource * timer = nullptr;
    OSAction * tick = nullptr;
    auto queue = GetWorkQueue();
    if ((result = IOTimerDispatchSource::Create(queue.get(), &timer)) == kIOReturnSuccess) {
        ivars->timer = OSSharedPtr(timer, OSNoRetain);
        if ((result = CreateActionTick(0, &tick)) == kIOReturnSuccess) {
            ivars->tick = OSSharedPtr(tick, OSNoRetain);
            result = timer->SetHandler(tick);
        }
    }
    if (result == kIOReturnSuccess) {
        result = addMicrophone(this, ivars);
    }
    if (result == kIOReturnSuccess) {
        result = RegisterService();
    }
    if (result != kIOReturnSuccess) {
        os_log(OS_LOG_DEFAULT, "microphone: didn't start: %{public}x", result);
        Stop(provider, SUPERDISPATCH);
    }
    return result;
}

kern_return_t IMPL(MicrophoneDriver, Stop)
{
    if (ivars->timer) {
        ivars->timer->SetEnable(false);
    }
    return Stop(provider, SUPERDISPATCH);
}

kern_return_t IMPL(MicrophoneDriver, NewUserClient)
{
    if (type == kIOUserAudioDriverUserClientType) {
        return NewUserClient(type, userClient, SUPERDISPATCH);
    }
    IOService * client = nullptr;
    kern_return_t result = Create(this, "MicrophoneClientProperties", &client);
    if (result != kIOReturnSuccess) {
        return result;
    }
    *userClient = OSDynamicCast(IOUserClient, client);
    if (*userClient == nullptr) {
        client->release();
        return kIOReturnError;
    }
    return kIOReturnSuccess;
}

static void stamp(MicrophoneDriver_IVars * ivars)
{
    uint64_t next = ivars->started + static_cast<uint64_t>((ivars->periods + 1) * ivars->ticksPerPeriod);
    ivars->device->UpdateCurrentZeroTimestamp(
        ivars->periods * kPeriod, ivars->started + static_cast<uint64_t>(ivars->periods * ivars->ticksPerPeriod));
    ivars->timer->WakeAtTime(kIOTimerClockMachAbsoluteTime, next, 0);
}

kern_return_t MicrophoneDriver::StartDevice(IOUserAudioObjectID device, IOUserAudioStartStopFlags flags)
{
    __block kern_return_t result = super::StartDevice(device, flags);
    if (result == kIOReturnSuccess) {
        GetWorkQueue()->DispatchSync(^{
            ivars->started = mach_absolute_time();
            ivars->periods = 0;
            ivars->timer->SetEnable(true);
            stamp(ivars);
        });
    }
    return result;
}

kern_return_t MicrophoneDriver::StopDevice(IOUserAudioObjectID device, IOUserAudioStartStopFlags flags)
{
    GetWorkQueue()->DispatchSync(^{
        ivars->timer->SetEnable(false);
    });
    return super::StopDevice(device, flags);
}

void IMPL(MicrophoneDriver, Tick)
{
    ivars->periods++;
    stamp(ivars);
}

void MicrophoneDriver::Write(const int16_t * samples, uint32_t frames)
{
    IOLockLock(ivars->lock);
    ivars->feed->write(samples, frames);
    IOLockUnlock(ivars->lock);
}

void MicrophoneDriver::Clear()
{
    IOLockLock(ivars->lock);
    ivars->feed->clear();
    if (ivars->ring != nullptr) {
        memset(ivars->ring, 0, kPeriod * kFrameSize);
    }
    IOLockUnlock(ivars->lock);
}
