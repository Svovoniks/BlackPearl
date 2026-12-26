using System.IO;

namespace BlackPearl.Desktop;

internal sealed partial class PhoneLibrary
{
    // The picture at most width pixels wide, as JPEG, never enlarged, or why there is none.
    private static (byte[]? Bytes, string Problem) Picture(string path, int width)
    {
        if (!File.Exists(path)) return (null, "missing-file");
        try
        {
            using var file = File.OpenRead(path);
            var frame = System.Windows.Media.Imaging.BitmapDecoder.Create(file, System.Windows.Media.Imaging.BitmapCreateOptions.DelayCreation, System.Windows.Media.Imaging.BitmapCacheOption.None).Frames[0];
            file.Position = 0;
            var bitmap = new System.Windows.Media.Imaging.BitmapImage(); bitmap.BeginInit();
            bitmap.DecodePixelWidth = Math.Min(width, frame.PixelWidth); bitmap.CacheOption = System.Windows.Media.Imaging.BitmapCacheOption.OnLoad; bitmap.StreamSource = file; bitmap.EndInit(); bitmap.Freeze();
            var encoder = new System.Windows.Media.Imaging.JpegBitmapEncoder { QualityLevel = 85 };
            encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(bitmap));
            using var output = new MemoryStream(); encoder.Save(output);
            return (output.ToArray(), "");
        }
        catch (Exception ex) { return (null, "unreadable:" + ex.GetType().Name); }
    }
}
