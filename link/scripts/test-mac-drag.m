// Real AppKit types, private pasteboard, generated preview. No cursor
// movements, global clipboard access or permission prompts.
#import "../crates/link-input/native/drag.m"
#import "../crates/link-input/native/browser.m"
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
        assert(([board setPropertyList:@[@[site.absoluteString],@[@"Private tab title"]]
                       forType:@"WebURLsWithTitlesPboardType"]));
        assert([el_read_drag(board) isEqual:site.absoluteString]);
        [board clearContents];
        assert(([board setPropertyList:@[@[@"file:///tmp/other"],@[@"Not a website"]]
                       forType:@"WebURLsWithTitlesPboardType"]));
        assert(!el_read_drag(board));
        [board clearContents];
        assert(([board writeObjects:@[site.absoluteString]]));
        assert(!el_read_drag(board));
        [board clearContents];
        assert([board writeObjects:@[@"text selection"]]);
        assert(!el_read_drag(board));
        [board releaseGlobally];

        assert(supportedBrowser(@"com.apple.Safari"));
        assert(supportedBrowser(@"com.microsoft.edgemac"));
        assert(!supportedBrowser(@"com.apple.finder"));
        assert(tabRole(@"AXRadioButton",nil,@"AXTabGroup"));
        assert(tabRole(@"AXButton",@"AXTabButton",@"AXGroup"));
        assert(!tabRole(@"AXRadioButton",nil,@"AXRadioGroup"));
        assert(!tabRole(@"AXButton",nil,@"AXToolbar"));
        assert([webAddress(site) isEqual:site.absoluteString]);
        assert([webAddress(@"https://example.org/a%20b?p=1&x=2#here")
                  isEqual:@"https://example.org/a%20b?p=1&x=2#here"]);
        assert(!webAddress(@"javascript:void(0)"));
        assert(!webAddress(@"https://user:password@example.org/"));
        assert(!webAddress(sample));
        assert(!browserForScheme(@"file"));
        if (getenv("GITHUB_ACTIONS")) {
            for (NSString *scheme in @[@"http",@"https"]) {
                NSURL *browser = browserForScheme(scheme);
                assert(browser.fileURL);
                assert([[NSFileManager defaultManager] fileExistsAtPath:browser.path]);
                NSLog(@"Default %@ browser resolved by macOS: %@",scheme,browser.lastPathComponent);
            }
        }
        puts("Safari drag URLs, browser roles, exact web addresses and scheme restrictions passed.");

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
