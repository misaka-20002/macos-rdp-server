// What the server calls (see src/audio_driver.rs). All sound is stereo 16-bit frames at 44.1 kHz.
//   0, with up to 4096 bytes  sound for the microphone
//   1                         show the speaker, until this connection closes
//                             Both fail with kIOReturnExclusiveAccess while another connection has it.
//   2, for up to 4096 bytes   sound that apps played on the speaker, none if there is no more
#include <DriverKit/DriverKit.h>
#include <DriverKit/OSCollections.h>
#include "MicrophoneClient.h"
#include "MicrophoneDriver.h"

static const size_t kFrame = 2 * sizeof(int16_t);
static const size_t kMaxBytes = 4096;

struct MicrophoneClient_IVars {
    MicrophoneDriver * driver; // while the server is allowed and connected
    bool microphone; // it fed the microphone
    bool speaker;    // it asked for the speaker
};

bool MicrophoneClient::init()
{
    if (!super::init()) {
        return false;
    }
    ivars = IONewZero(MicrophoneClient_IVars, 1);
    return ivars != nullptr;
}

void MicrophoneClient::free()
{
    if (ivars != nullptr) {
        OSSafeReleaseNULL(ivars->driver);
    }
    IOSafeDeleteNULL(ivars, MicrophoneClient_IVars, 1);
    super::free();
}

/// Only the server may feed the microphone, or hear what the Mac plays: another program could speak for the person
/// using it, or listen in.
static bool isServer(MicrophoneClient * client)
{
    OSDictionary * properties = nullptr;
    OSDictionary * entitlements = nullptr;
    bool same = false;
    if (client->CopyProperties(&properties) == kIOReturnSuccess &&
        client->CopyClientEntitlements(&entitlements) == kIOReturnSuccess && properties && entitlements) {
        OSString * wanted = OSDynamicCast(OSString, OSDictionaryGetValue(properties, "ServerIdentifier"));
        OSString * actual =
            OSDynamicCast(OSString, OSDictionaryGetValue(entitlements, "com.apple.application-identifier"));
        same = wanted && actual && wanted->getLength() > 0 && wanted->isEqualTo(actual);
    }
    OSSafeReleaseNULL(properties);
    OSSafeReleaseNULL(entitlements);
    return same;
}

kern_return_t IMPL(MicrophoneClient, Start)
{
    kern_return_t result = Start(provider, SUPERDISPATCH);
    if (result != kIOReturnSuccess) {
        return result;
    }
    MicrophoneDriver * driver = OSDynamicCast(MicrophoneDriver, provider);
    if (driver == nullptr || !isServer(this)) {
        os_log(OS_LOG_DEFAULT, "microphone: refusing a program that isn't macOS RDP Server");
        Stop(provider, SUPERDISPATCH);
        return kIOReturnNotPermitted;
    }
    driver->retain();
    ivars->driver = driver;
    return kIOReturnSuccess;
}

kern_return_t IMPL(MicrophoneClient, Stop)
{
    if (ivars->driver != nullptr && ivars->microphone) {
        ivars->driver->Clear(this);
    }
    if (ivars->driver != nullptr && ivars->speaker) {
        ivars->driver->RemoveSpeaker();
    }
    OSSafeReleaseNULL(ivars->driver);
    return Stop(provider, SUPERDISPATCH);
}

kern_return_t MicrophoneClient::ExternalMethod(uint64_t selector, IOUserClientMethodArguments * arguments,
                                               const IOUserClientMethodDispatch * dispatch, OSObject * target,
                                               void * reference)
{
    if (ivars->driver == nullptr) {
        return kIOReturnNotPermitted;
    }
    switch (selector) {
    case 0: {
        OSData * sound = arguments->structureInput;
        if (sound == nullptr || sound->getLength() % kFrame != 0) {
            return kIOReturnBadArgument;
        }
        ivars->microphone = true;
        return ivars->driver->Write(this, static_cast<const int16_t *>(sound->getBytesNoCopy()),
                                    static_cast<uint32_t>(sound->getLength() / kFrame));
    }
    case 1: {
        kern_return_t result = ivars->speaker ? kIOReturnSuccess : ivars->driver->AddSpeaker();
        ivars->speaker = result == kIOReturnSuccess;
        return result;
    }
    case 2: {
        if (!ivars->speaker) {
            return kIOReturnNotOpen;
        }
        int16_t samples[kMaxBytes / sizeof(int16_t)];
        uint64_t most = arguments->structureOutputMaximumSize;
        most = (most < kMaxBytes ? most : kMaxBytes) / kFrame;
        uint32_t frames = ivars->driver->Read(samples, static_cast<uint32_t>(most));
        arguments->structureOutput = OSData::withBytes(samples, frames * kFrame);
        return arguments->structureOutput != nullptr ? kIOReturnSuccess : kIOReturnNoMemory;
    }
    default:
        return kIOReturnUnsupported;
    }
}
