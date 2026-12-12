# Boardviewer UI customizations v1.1

This branch builds the Multi-Tab Windows package with the following changes:

- Pure black board canvas background.
- White component outlines on TOP and BOTTOM.
- Component designator text scales with zoom in both CPU and Skia renderers.
- Component and Net panels moved to the right with a narrower default allocation.
- Smaller Component/Net panel padding, row height, and default columns.
- Selecting a net highlights every component that has a pin on that net, even when trace rendering is disabled.

The source archive remains unchanged. The packaging workflow applies the patch after extracting the archive, then runs the existing Windows build and test process.
