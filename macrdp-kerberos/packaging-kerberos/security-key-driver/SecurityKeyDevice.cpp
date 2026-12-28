#include <DriverKit/DriverKit.h>
#include <DriverKit/OSCollections.h>
#include <HIDDriverKit/HIDDriverKit.h>
#include "SecurityKeyClient.h"
#include "SecurityKeyDevice.h"

static const size_t kReport = 64;

/// One 64-byte report each way, on the FIDO usage page. The same as in src/security_key/device.rs.
static const uint8_t kDescriptor[] = {
    0x06, 0xD0, 0xF1,                         // usage page: FIDO alliance
    0x09, 0x01,                               // usage: authenticator
    0xA1, 0x01,                               // collection: application
    0x09, 0x20, 0x15, 0x00, 0x26, 0xFF, 0x00, // data in, 0 to 255
    0x75, 0x08, 0x95, 0x40, 0x81, 0x02,       // 64 bytes
    0x09, 0x21, 0x15, 0x00, 0x26, 0xFF, 0x00, // data out, 0 to 255
    0x75, 0x08, 0x95, 0x40, 0x91, 0x02,       // 64 bytes
    0xC0,
};

struct SecurityKeyDevice_IVars {
    SecurityKeyClient * client;
};

bool SecurityKeyDevice::init()
{
    if (!super::init()) {
        return false;
    }
    ivars = IONewZero(SecurityKeyDevice_IVars, 1);
    return ivars != nullptr;
}

void SecurityKeyDevice::free()
{
    IOSafeDeleteNULL(ivars, SecurityKeyDevice_IVars, 1);
    super::free();
}

bool SecurityKeyDevice::handleStart(IOService * provider)
{
    // Not retained: the client is this object's provider, and outlives it.
    ivars->client = OSDynamicCast(SecurityKeyClient, provider);
    return ivars->client != nullptr && super::handleStart(provider);
}

kern_return_t IMPL(SecurityKeyDevice, Stop)
{
    ivars->client = nullptr;
    return Stop(provider, SUPERDISPATCH);
}

static void setString(OSDictionary * dictionary, const char * key, const char * value)
{
    if (OSString * string = OSString::withCString(value)) {
        OSDictionarySetValue(dictionary, key, string);
        string->release();
    }
}

static void setNumber(OSDictionary * dictionary, const char * key, uint32_t value)
{
    if (OSNumber * number = OSNumber::withNumber(value, 32)) {
        OSDictionarySetValue(dictionary, key, number);
        number->release();
    }
}

OSDictionary * SecurityKeyDevice::newDeviceDescription()
{
    OSDictionary * description = OSDictionary::withCapacity(8);
    if (description == nullptr) {
        return nullptr;
    }
    // Without this, macOS doesn't announce the device to programs.
    OSDictionarySetValue(description, "RegisterService", kOSBooleanTrue);
    setString(description, kIOHIDManufacturerKey, "macOS RDP Server");
    setString(description, kIOHIDProductKey, "Remote client's authenticator");
    setString(description, kIOHIDTransportKey, "Virtual");
    // 0x1209/0x0001: pid.codes' IDs for tests, not a vendor's.
    setNumber(description, kIOHIDVendorIDKey, 0x1209);
    setNumber(description, kIOHIDProductIDKey, 0x0001);
    setNumber(description, kIOHIDPrimaryUsagePageKey, 0xF1D0);
    setNumber(description, kIOHIDPrimaryUsageKey, 0x01);
    return description;
}

OSData * SecurityKeyDevice::newReportDescriptor()
{
    return OSData::withBytes(kDescriptor, sizeof(kDescriptor));
}

kern_return_t SecurityKeyDevice::setReport(IOMemoryDescriptor * report, IOHIDReportType reportType,
                                           IOOptionBits options, uint32_t completionTimeout, OSAction * action)
{
    if (reportType != kIOHIDReportTypeOutput || ivars->client == nullptr) {
        return kIOReturnUnsupported;
    }
    uint64_t length = 0;
    kern_return_t result = report->GetLength(&length);
    if (result != kIOReturnSuccess || length != kReport) {
        return kIOReturnBadArgument;
    }
    IOMemoryMap * map = nullptr;
    result = report->CreateMapping(0, 0, 0, 0, 0, &map);
    if (result != kIOReturnSuccess) {
        return result;
    }
    uint8_t bytes[kReport];
    memcpy(bytes, reinterpret_cast<const void *>(map->GetAddress()), kReport);
    OSSafeReleaseNULL(map);
    ivars->client->Deliver(bytes);
    CompleteReport(action, kIOReturnSuccess, kReport);
    return kIOReturnSuccess;
}
