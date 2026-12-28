#include <DriverKit/DriverKit.h>
#include <DriverKit/IOUserClient.h>
#include "SecurityKeyDriver.h"

kern_return_t IMPL(SecurityKeyDriver, Start)
{
    kern_return_t result = Start(provider, SUPERDISPATCH);
    if (result == kIOReturnSuccess) {
        result = RegisterService();
    }
    return result;
}

kern_return_t IMPL(SecurityKeyDriver, NewUserClient)
{
    IOService * client = nullptr;
    kern_return_t result = Create(this, "UserClientProperties", &client);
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
