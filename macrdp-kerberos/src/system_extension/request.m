// Asks macOS to install or remove a system extension that is inside the app (OSSystemExtensionRequest).
#import <Foundation/Foundation.h>
#import <SystemExtensions/SystemExtensions.h>

typedef void (*MacrdpExtensionStatus)(int status, const char *detail);

// In the order of `Status` in mod.rs.
enum { StatusReady, StatusNeedsApproval, StatusNeedsRestart, StatusFailed };

@interface MacrdpExtensionRequest : NSObject <OSSystemExtensionRequestDelegate>
@property(nonatomic) MacrdpExtensionStatus report;
@end

@implementation MacrdpExtensionRequest
- (OSSystemExtensionReplacementAction)request:(OSSystemExtensionRequest *)request
                  actionForReplacingExtension:(OSSystemExtensionProperties *)existing
                                withExtension:(OSSystemExtensionProperties *)ext {
    return OSSystemExtensionReplacementActionReplace;
}
- (void)requestNeedsUserApproval:(OSSystemExtensionRequest *)request {
    self.report(StatusNeedsApproval, "");
}
- (void)request:(OSSystemExtensionRequest *)request didFinishWithResult:(OSSystemExtensionRequestResult)result {
    self.report(result == OSSystemExtensionRequestCompleted ? StatusReady : StatusNeedsRestart, "");
}
- (void)request:(OSSystemExtensionRequest *)request didFailWithError:(NSError *)error {
    NSString *detail = [NSString stringWithFormat:@"%@ %ld: %@", error.domain, (long)error.code,
                                                  error.localizedDescription];
    self.report(StatusFailed, detail.UTF8String);
}
@end

/// Installs or removes `<app's bundle ID>.<name>`. False when this program isn't an app with that extension inside.
/// Otherwise `report` is called, from another thread.
bool macrdp_request_system_extension(const char *name, bool install, MacrdpExtensionStatus report) {
    @autoreleasepool {
        NSBundle *app = NSBundle.mainBundle;
        if (app.bundleIdentifier == nil) {
            return false;
        }
        NSString *identifier = [NSString stringWithFormat:@"%@.%s", app.bundleIdentifier, name];
        NSString *folder = [app.bundlePath stringByAppendingPathComponent:@"Contents/Library/SystemExtensions"];
        NSString *path = [folder stringByAppendingPathComponent:identifier];
        NSFileManager *files = NSFileManager.defaultManager;
        if (![files fileExistsAtPath:[path stringByAppendingPathExtension:@"dext"]] &&
            ![files fileExistsAtPath:[path stringByAppendingPathExtension:@"systemextension"]]) {
            return false;
        }
        // The request holds its delegate weakly.
        static NSMutableArray *delegates;
        static dispatch_once_t once;
        dispatch_once(&once, ^{ delegates = [NSMutableArray new]; });
        MacrdpExtensionRequest *delegate = [MacrdpExtensionRequest new];
        delegate.report = report;
        @synchronized(delegates) {
            [delegates addObject:delegate];
        }
        dispatch_queue_t queue = dispatch_queue_create("macrdp.system-extension", DISPATCH_QUEUE_SERIAL);
        OSSystemExtensionRequest *request =
            install ? [OSSystemExtensionRequest activationRequestForExtension:identifier queue:queue]
                    : [OSSystemExtensionRequest deactivationRequestForExtension:identifier queue:queue];
        request.delegate = delegate;
        [OSSystemExtensionManager.sharedManager submitRequest:request];
        return true;
    }
}
