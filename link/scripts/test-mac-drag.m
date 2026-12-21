// Real AppKit types, private pasteboard, generated preview. No cursor
// movements, global clipboard access or permission prompts.
#import "../crates/link-input/native/drag.m"
#include <assert.h>

int main(int argc, char **argv) {
    @autoreleasepool {
        assert(argc == 2);
        prepare();
        NSPasteboard *board = [NSPasteboard pasteboardWithUniqueName];
        NSURL *sample = [NSURL fileURLWithPath:[NSString stringWithUTF8String:argv[1]]];
        assert([board writeObjects:@[sample]]);
        NSArray *paths = el_read_drag(board);
        assert(paths.count == 1 && [paths.firstObject isEqual:sample.path]);
        [board clearContents];
        NSURL *site = [NSURL URLWithString:@"https://example.org/a?b=1#test"];
        assert([board writeObjects:@[site]]);
        assert([el_read_drag(board) isEqual:site.absoluteString]);
        [board clearContents];
        assert([board writeObjects:@[@"text selection"]]);
        assert(!el_read_drag(board));
        [board releaseGlobally];

        __block NSData *data = nil;
        dispatch_semaphore_t ready = dispatch_semaphore_create(0);
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
            uint8_t bytes[262144];
            size_t n = el_icon(sample.fileSystemRepresentation,bytes,sizeof(bytes));
            data = [NSData dataWithBytes:bytes length:n];
            dispatch_semaphore_signal(ready);
        });
        double deadline=NSProcessInfo.processInfo.systemUptime+10;
        while (dispatch_semaphore_wait(ready,DISPATCH_TIME_NOW)) {
            assert(NSProcessInfo.processInfo.systemUptime < deadline);
            el_pump();
        }
        NSImage *image = [[NSImage alloc] initWithData:data];
        assert(image && image.size.width == 96 && image.size.height == 96);
        puts("AppKit URLs and 96px preview passed.");
    }
    return 0;
}
