// What the server calls (see src/security_key/driver.rs):
//   0, with a completion  plugs the key in; each report from macOS then comes as 8 numbers holding its 64 bytes
//   1, with 64 bytes      sends a report from the key to macOS
#include <DriverKit/DriverKit.h>
#include <DriverKit/IOBufferMemoryDescriptor.h>
#include <DriverKit/OSCollections.h>
#include <HIDDriverKit/HIDDriverKit.h>
#include <time.h>
#include "SecurityKeyClient.h"
#include "SecurityKeyDevice.h"

static const size_t kReport = 64;

struct SecurityKeyClient_IVars {
    bool allowed;
    OSAction * reports;
    SecurityKeyDevice * device;
};

bool SecurityKeyClient::init()
{
    if (!super::init()) {
        return false;
    }
    ivars = IONewZero(SecurityKeyClient_IVars, 1);
    return ivars != nullptr;
}

void SecurityKeyClient::free()
{
    if (ivars != nullptr) {
        OSSafeReleaseNULL(ivars->reports);
        OSSafeReleaseNULL(ivars->device);
    }
    IOSafeDeleteNULL(ivars, SecurityKeyClient_IVars, 1);
    super::free();
}

/// Only the server may act as the key: another program could read what sites ask, and answer for it.
static bool isServer(SecurityKeyClient * client)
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

kern_return_t IMPL(SecurityKeyClient, Start)
{
    kern_return_t result = Start(provider, SUPERDISPATCH);
    if (result != kIOReturnSuccess) {
        return result;
    }
    ivars->allowed = isServer(this);
    if (!ivars->allowed) {
        os_log(OS_LOG_DEFAULT, "security key: refusing a program that isn't macOS RDP Server");
        Stop(provider, SUPERDISPATCH);
        return kIOReturnNotPermitted;
    }
    return kIOReturnSuccess;
}

kern_return_t IMPL(SecurityKeyClient, Stop)
{
    // The key goes with its provider, this object.
    OSSafeReleaseNULL(ivars->reports);
    OSSafeReleaseNULL(ivars->device);
    return Stop(provider, SUPERDISPATCH);
}

void SecurityKeyClient::Deliver(const uint8_t * report)
{
    if (ivars->reports == nullptr) {
        return;
    }
    IOUserClientAsyncArgumentsArray data = {};
    memcpy(data, report, kReport);
    AsyncCompletion(ivars->reports, kIOReturnSuccess, data, kReport / sizeof(data[0]));
}

static kern_return_t plugIn(SecurityKeyClient * client, SecurityKeyClient_IVars * ivars, OSAction * reports)
{
    if (reports == nullptr) {
        return kIOReturnBadArgument;
    }
    if (ivars->device != nullptr) {
        return kIOReturnBusy;
    }
    reports->retain();
    ivars->reports = reports;
    IOService * service = nullptr;
    kern_return_t result = client->Create(client, "DeviceProperties", &service);
    if (result == kIOReturnSuccess) {
        ivars->device = OSDynamicCast(SecurityKeyDevice, service);
        if (ivars->device == nullptr) {
            OSSafeReleaseNULL(service);
            result = kIOReturnError;
        }
    }
    if (result != kIOReturnSuccess) {
        OSSafeReleaseNULL(ivars->reports);
    }
    return result;
}

static kern_return_t sendReport(SecurityKeyClient_IVars * ivars, OSData * report)
{
    if (ivars->device == nullptr) {
        return kIOReturnNotOpen;
    }
    if (report == nullptr || report->getLength() != kReport) {
        return kIOReturnBadArgument;
    }
    IOBufferMemoryDescriptor * memory = nullptr;
    kern_return_t result = IOBufferMemoryDescriptor::Create(kIOMemoryDirectionInOut, kReport, 0, &memory);
    if (result != kIOReturnSuccess) {
        return result;
    }
    IOAddressSegment range = {};
    result = memory->GetAddressRange(&range);
    if (result == kIOReturnSuccess && range.length >= kReport) {
        memcpy(reinterpret_cast<void *>(range.address), report->getBytesNoCopy(), kReport);
        result = memory->SetLength(kReport);
        if (result == kIOReturnSuccess) {
            result = ivars->device->handleReport(mach_absolute_time(), memory, kReport, kIOHIDReportTypeInput, 0);
        }
    }
    OSSafeReleaseNULL(memory);
    return result;
}

kern_return_t SecurityKeyClient::ExternalMethod(uint64_t selector, IOUserClientMethodArguments * arguments,
                                                const IOUserClientMethodDispatch * dispatch, OSObject * target,
                                                void * reference)
{
    if (!ivars->allowed) {
        return kIOReturnNotPermitted;
    }
    switch (selector) {
        case 0:
            return plugIn(this, ivars, arguments->completion);
        case 1:
            return sendReport(ivars, arguments->structureInput);
        default:
            return kIOReturnUnsupported;
    }
}
