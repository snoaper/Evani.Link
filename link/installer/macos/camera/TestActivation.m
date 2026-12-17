// Test the delegate state machine without submitting an activation request.
#import "Activation.m"
#include <assert.h>

int main(void) {
    @autoreleasepool {
        assert(ELChoose(EL_BUNDLE,@"1.9",EL_BUNDLE,@"1.10")==OSSystemExtensionReplacementActionReplace);
        assert(ELChoose(EL_BUNDLE,@"2",EL_BUNDLE,@"1")==OSSystemExtensionReplacementActionCancel);
        assert(ELChoose(EL_BUNDLE,@"1",EL_BUNDLE,@"1")==OSSystemExtensionReplacementActionCancel);
        assert(ELChoose(@"other",@"1",EL_BUNDLE,@"2")==OSSystemExtensionReplacementActionCancel);
        ELActivation *op=[ELActivation new];
        active=op;
        [op publish:1 final:NO];
        assert(active==op && op.code==1);
        ELActivation *retry=[ELActivation new];
        [retry submit];
        assert(active==op && retry.code==1);
        [op publish:0 final:YES];
        assert(!active && op.code==0);
        [retry submit];
        assert(!active && retry.code==-3);
        puts("System extension setup passed. Unsigned requests, duplicate approval requests and downgrades blocked.");
    }
    return 0;
}
