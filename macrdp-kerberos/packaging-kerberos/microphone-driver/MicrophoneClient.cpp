// What the server calls (see src/audin/driver_sink.rs):
//   0, with up to 4096 bytes  sound: stereo 16-bit frames at 44.1 kHz
#include <DriverKit/DriverKit.h>
#include <DriverKit/OSCollections.h>
#include "MicrophoneClient.h"
#include "MicrophoneDriver.h"

static const size_t kFrame = 2 * sizeof(int16_t);

struct MicrophoneClient_IVars {
    MicrophoneDriver * driver; // while the server is allowed and connected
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

/// Only the server may feed the microphone: another program could speak for the person using it.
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
    if (ivars->driver != nullptr) {
        ivars->driver->Clear();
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
    if (selector != 0) {
        return kIOReturnUnsupported;
    }
    OSData * sound = arguments->structureInput;
    if (sound == nullptr || sound->getLength() % kFrame != 0) {
        return kIOReturnBadArgument;
    }
    ivars->driver->Write(static_cast<const int16_t *>(sound->getBytesNoCopy()),
                         static_cast<uint32_t>(sound->getLength() / kFrame));
    return kIOReturnSuccess;
}
