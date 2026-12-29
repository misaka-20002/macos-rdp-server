#include <AudioDriverKit/AudioDriverKit.h>
#include <DriverKit/DriverKit.h>
#include <DriverKit/IOBufferMemoryDescriptor.h>
#include <DriverKit/IOTimerDispatchSource.h>
#include <DriverKit/OSSharedPtr.h>
#include <time.h>
#include "MicrophoneDriver.h"
#include "MicrophoneFeed.h"
#include "SpeakerFeed.h"

/// The rings that Core Audio reads from and writes to; a device's clock is stamped each time its ring wraps.
static const uint32_t kPeriod = 16384;
static const uint32_t kChannels = MicrophoneFeed::kChannels;
static const size_t kFrameSize = kChannels * sizeof(float);
static_assert(SpeakerFeed::kChannels == kChannels);

/// A device with one stream, and its clock.
struct Device {
    OSSharedPtr<IOUserAudioDevice> device;
    OSSharedPtr<IOUserAudioStream> stream;
    OSSharedPtr<IOBufferMemoryDescriptor> memory;
    OSSharedPtr<IOTimerDispatchSource> timer;
    OSSharedPtr<OSAction> tick;
    float * ring;
    uint64_t started;
    uint64_t periods;
};

struct MicrophoneDriver_IVars {
    Device microphone;
    Device speaker;
    OSSharedPtr<IOUserAudioLevelControl> volume;
    OSSharedPtr<IOUserAudioBooleanControl> mute;
    IOLock * lock; // guards the feeds
    MicrophoneFeed * feed;
    SpeakerFeed * played;
    const void * speaking; // the connection that feeds the microphone; guarded by `lock`
    IOLock * usersLock;    // guards `speakerUsed`, and the speaker coming and going
    bool speakerUsed;
    double ticksPerPeriod;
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
    ivars->usersLock = IOLockAlloc();
    ivars->feed = new MicrophoneFeed;
    ivars->played = new SpeakerFeed;
    return ivars->lock != nullptr && ivars->usersLock != nullptr && ivars->feed != nullptr && ivars->played != nullptr;
}

static void forget(Device & device)
{
    device.device.reset();
    device.stream.reset();
    device.memory.reset();
    device.timer.reset();
    device.tick.reset();
}

void MicrophoneDriver::free()
{
    if (ivars != nullptr) {
        forget(ivars->microphone);
        forget(ivars->speaker);
        ivars->volume.reset();
        ivars->mute.reset();
        delete ivars->feed;
        delete ivars->played;
        if (ivars->lock != nullptr) {
            IOLockFree(ivars->lock);
        }
        if (ivars->usersLock != nullptr) {
            IOLockFree(ivars->usersLock);
        }
    }
    IOSafeDeleteNULL(ivars, MicrophoneDriver_IVars, 1);
    super::free();
}

/// What the two devices have in common.
static kern_return_t create(MicrophoneDriver * driver, Device & to, const char * uidText, const char * modelText,
                            const char * nameText, IOUserAudioStreamDirection direction,
                            IOUserAudioStreamTerminalType terminal)
{
    auto uid = OSSharedPtr(OSString::withCString(uidText), OSNoRetain);
    auto model = OSSharedPtr(OSString::withCString(modelText), OSNoRetain);
    auto maker = OSSharedPtr(OSString::withCString("macrdp"), OSNoRetain);
    auto name = OSSharedPtr(OSString::withCString(nameText), OSNoRetain);
    to.device = IOUserAudioDevice::Create(driver, false, uid.get(), model.get(), maker.get(), kPeriod);
    if (!to.device) {
        return kIOReturnNoMemory;
    }
    IOBufferMemoryDescriptor * memory = nullptr;
    kern_return_t result = IOBufferMemoryDescriptor::Create(kIOMemoryDirectionInOut, kPeriod * kFrameSize, 0, &memory);
    if (result != kIOReturnSuccess) {
        return result;
    }
    to.memory = OSSharedPtr(memory, OSNoRetain);
    IOAddressSegment range = {};
    result = memory->GetAddressRange(&range);
    if (result != kIOReturnSuccess) {
        return result;
    }
    to.ring = reinterpret_cast<float *>(range.address);
    memset(to.ring, 0, kPeriod * kFrameSize);
    to.stream = IOUserAudioStream::Create(driver, direction, memory);
    if (!to.stream) {
        return kIOReturnNoMemory;
    }

    double rate = MicrophoneFeed::kRate;
    IOUserAudioStreamBasicDescription format = {
        rate,
        IOUserAudioFormatID::LinearPCM,
        static_cast<IOUserAudioFormatFlags>(static_cast<uint32_t>(IOUserAudioFormatFlags::FormatFlagIsFloat) |
                                            static_cast<uint32_t>(IOUserAudioFormatFlags::FormatFlagsNativeEndian) |
                                            static_cast<uint32_t>(IOUserAudioFormatFlags::FormatFlagIsPacked)),
        kFrameSize, 1, kFrameSize, kChannels, 8 * sizeof(float), 0,
    };
    bool output = direction == IOUserAudioStreamDirection::Output;
    to.stream->SetName(name.get());
    to.stream->SetTerminalType(terminal);
    to.device->SetName(name.get());
    to.device->SetAvailableSampleRates(&rate, 1);
    to.device->SetSampleRate(rate);
    to.device->SetCanBeDefaultInputDevice(!output);
    to.device->SetCanBeDefaultOutputDevice(output);
    to.device->SetCanBeDefaultSystemOutputDevice(output);
    if ((result = to.stream->SetAvailableStreamFormats(&format, 1)) != kIOReturnSuccess ||
        (result = to.stream->SetCurrentStreamFormat(&format)) != kIOReturnSuccess) {
        return result;
    }
    return to.device->AddStream(to.stream.get());
}

static kern_return_t addMicrophone(MicrophoneDriver * driver, MicrophoneDriver_IVars * ivars)
{
    Device & microphone = ivars->microphone;
    kern_return_t result = create(driver, microphone, "macrdp-microphone", "macrdp-microphone-model",
                                  "macrdp Microphone", IOUserAudioStreamDirection::Input,
                                  IOUserAudioStreamTerminalType::Microphone);
    if (result != kIOReturnSuccess) {
        return result;
    }
    // Runs on Core Audio's realtime thread. The lock is only ever held to copy a few milliseconds of sound.
    result = microphone.device->SetIOOperationHandler(^kern_return_t(
        IOUserAudioObjectID, IOUserAudioIOOperation operation, uint32_t frames, uint64_t time, uint64_t) {
        if (operation == IOUserAudioIOOperationBeginRead && frames <= kPeriod) {
            IOLockLock(ivars->lock);
            ivars->feed->read(time, frames, ivars->microphone.ring, kPeriod);
            IOLockUnlock(ivars->lock);
        }
        return kIOReturnSuccess;
    });
    return result == kIOReturnSuccess ? driver->AddObject(microphone.device.get()) : result;
}

/// The speaker, which Core Audio doesn't see yet (see `AddSpeaker`).
static kern_return_t createSpeaker(MicrophoneDriver * driver, MicrophoneDriver_IVars * ivars)
{
    Device & speaker = ivars->speaker;
    // The name that Windows gives it in a session.
    kern_return_t result =
        create(driver, speaker, "macrdp-speaker", "macrdp-speaker-model", "Remote Audio",
               IOUserAudioStreamDirection::Output, IOUserAudioStreamTerminalType::Speaker);
    if (result != kIOReturnSuccess) {
        return result;
    }
    // Core Audio keeps what the user sets, also from one session to the next. `Read` applies it.
    ivars->volume = IOUserAudioLevelControl::Create(driver, true, 0, {-64, 0}, IOUserAudioObjectPropertyElementMain,
                                                    IOUserAudioObjectPropertyScope::Output,
                                                    IOUserAudioClassID::VolumeControl);
    ivars->mute = IOUserAudioBooleanControl::Create(driver, true, false, IOUserAudioObjectPropertyElementMain,
                                                    IOUserAudioObjectPropertyScope::Output,
                                                    IOUserAudioClassID::MuteControl);
    if (!ivars->volume || !ivars->mute) {
        return kIOReturnNoMemory;
    }
    if ((result = speaker.device->AddControl(ivars->volume.get())) != kIOReturnSuccess ||
        (result = speaker.device->AddControl(ivars->mute.get())) != kIOReturnSuccess) {
        return result;
    }
    // As for the microphone.
    return speaker.device->SetIOOperationHandler(^kern_return_t(
        IOUserAudioObjectID, IOUserAudioIOOperation operation, uint32_t frames, uint64_t time, uint64_t) {
        if (operation == IOUserAudioIOOperationWriteEnd && frames <= kPeriod) {
            IOLockLock(ivars->lock);
            ivars->played->write(time, frames, ivars->speaker.ring, kPeriod);
            IOLockUnlock(ivars->lock);
        }
        return kIOReturnSuccess;
    });
}

static kern_return_t addClock(MicrophoneDriver * driver, IODispatchQueue * queue, Device & to, OSAction * tick)
{
    to.tick = OSSharedPtr(tick, OSNoRetain);
    IOTimerDispatchSource * timer = nullptr;
    kern_return_t result = IOTimerDispatchSource::Create(queue, &timer);
    if (result != kIOReturnSuccess) {
        return result;
    }
    to.timer = OSSharedPtr(timer, OSNoRetain);
    return timer->SetHandler(tick);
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

    auto queue = GetWorkQueue();
    Device * devices[] = {&ivars->microphone, &ivars->speaker};
    for (Device * device : devices) {
        OSAction * tick = nullptr;
        if (result == kIOReturnSuccess && (result = CreateActionTick(0, &tick)) == kIOReturnSuccess) {
            result = addClock(this, queue.get(), *device, tick);
        }
    }
    if (result == kIOReturnSuccess) {
        result = addMicrophone(this, ivars);
    }
    if (result == kIOReturnSuccess) {
        result = createSpeaker(this, ivars);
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
    Device * devices[] = {&ivars->microphone, &ivars->speaker};
    for (Device * device : devices) {
        if (device->timer) {
            device->timer->SetEnable(false);
        }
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

static void stamp(Device & device, double ticksPerPeriod)
{
    uint64_t next = device.started + static_cast<uint64_t>((device.periods + 1) * ticksPerPeriod);
    device.device->UpdateCurrentZeroTimestamp(
        device.periods * kPeriod, device.started + static_cast<uint64_t>(device.periods * ticksPerPeriod));
    device.timer->WakeAtTime(kIOTimerClockMachAbsoluteTime, next, 0);
}

static Device & find(MicrophoneDriver_IVars * ivars, IOUserAudioObjectID device)
{
    return device == ivars->speaker.device->GetObjectID() ? ivars->speaker : ivars->microphone;
}

kern_return_t MicrophoneDriver::StartDevice(IOUserAudioObjectID device, IOUserAudioStartStopFlags flags)
{
    kern_return_t result = super::StartDevice(device, flags);
    if (result == kIOReturnSuccess) {
        Device * started = &find(ivars, device);
        if (started == &ivars->speaker) {
            IOLockLock(ivars->lock);
            ivars->played->start();
            IOLockUnlock(ivars->lock);
        }
        GetWorkQueue()->DispatchSync(^{
            started->started = mach_absolute_time();
            started->periods = 0;
            started->timer->SetEnable(true);
            stamp(*started, ivars->ticksPerPeriod);
        });
    }
    return result;
}

kern_return_t MicrophoneDriver::StopDevice(IOUserAudioObjectID device, IOUserAudioStartStopFlags flags)
{
    Device * stopped = &find(ivars, device);
    GetWorkQueue()->DispatchSync(^{
        stopped->timer->SetEnable(false);
    });
    return super::StopDevice(device, flags);
}

void IMPL(MicrophoneDriver, Tick)
{
    Device & device = action == ivars->speaker.tick.get() ? ivars->speaker : ivars->microphone;
    device.periods++;
    stamp(device, ivars->ticksPerPeriod);
}

kern_return_t MicrophoneDriver::Write(const void * connection, const int16_t * samples, uint32_t frames)
{
    kern_return_t result = kIOReturnExclusiveAccess;
    IOLockLock(ivars->lock);
    if (ivars->speaking == nullptr || ivars->speaking == connection) {
        ivars->speaking = connection;
        ivars->feed->write(samples, frames);
        result = kIOReturnSuccess;
    }
    IOLockUnlock(ivars->lock);
    return result;
}

void MicrophoneDriver::Clear(const void * connection)
{
    IOLockLock(ivars->lock);
    if (ivars->speaking != connection) {
        IOLockUnlock(ivars->lock);
        return;
    }
    ivars->speaking = nullptr;
    ivars->feed->clear();
    if (ivars->microphone.ring != nullptr) {
        memset(ivars->microphone.ring, 0, kPeriod * kFrameSize);
    }
    IOLockUnlock(ivars->lock);
}

static void devicesChanged(MicrophoneDriver * driver)
{
    IOUserAudioObjectPropertySelector changed[] = {'dev#', 'ownd'}; // the devices, the objects
    driver->PropertiesChanged(kIOUserAudioObjectIDDriver, changed, 2);
}

kern_return_t MicrophoneDriver::AddSpeaker()
{
    kern_return_t result = kIOReturnExclusiveAccess;
    IOLockLock(ivars->usersLock);
    if (!ivars->speakerUsed) {
        IOLockLock(ivars->lock);
        ivars->played->clear();
        IOLockUnlock(ivars->lock);
        result = AddObject(ivars->speaker.device.get());
        if (result == kIOReturnSuccess) {
            ivars->speakerUsed = true;
            devicesChanged(this);
        }
    }
    IOLockUnlock(ivars->usersLock);
    return result;
}

void MicrophoneDriver::RemoveSpeaker()
{
    IOLockLock(ivars->usersLock);
    if (ivars->speakerUsed) {
        ivars->speakerUsed = false;
        RemoveObject(ivars->speaker.device.get());
        GetWorkQueue()->DispatchSync(^{
            ivars->speaker.timer->SetEnable(false);
        });
        devicesChanged(this);
    }
    IOLockUnlock(ivars->usersLock);
}

uint32_t MicrophoneDriver::Read(int16_t * samples, uint32_t frames)
{
    float volume = ivars->mute->GetControlValue() ? 0 : ivars->volume->GetScalarValue();
    IOLockLock(ivars->lock);
    uint32_t count = ivars->played->read(samples, frames, volume);
    IOLockUnlock(ivars->lock);
    return count;
}
