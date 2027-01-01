module "default/math";

// Coefficients computed with mpmath (80 decimal digits). For ordinary asin and both atan variants,
// set b = 1/4 or 1 respectively, f(t) = (F(sqrt(t))/sqrt(t) - 1)/t.
// For n coefficients interpolate (f(t)-f(b))/(t-b) with chebyfit on [0,b]
// at n-1 nodes, then expand f(b) + (t-b)*fit (just f(b) for n=1).
// Thus x + x^3 P(x^2) has unit slope at zero and the two reductions meet at b.
// See the README for measured errors of each specialization.
internal interface IDefaultMath
{
    static This arcHalfPi();
    static This arcConstant(This value, This x);
    static This arcRoot(This t);
    static This asinPolynomial(This t);
    static This fastAsinPolynomial(This s);
    static This fastAcosPolynomial(This a);
    static This atanPolynomial<let Fast : bool>(This t);
}

T horner<T : __BuiltinFloatingPointType>(T p, T t, T c)
{
    __target_switch
    {
    case hlsl:
    case spirv:
        precise T result = p * t + c;
        return result;
    default:
        return p * t + c;
    }
}

internal extension half : IDefaultMath
{
    internal static half arcConstant(half value, half x) { return value; }

    internal static half arcHalfPi() { return 1.57079632679h; }

    internal static half arcRoot(half t)
    {
        return sqrt(t);
    }

    internal static half fastAsinPolynomial(half s)
    {
        half p = -0.358770h;
        p = p * s + 0.613172h;
        return p * s - 0.834418h;
    }

    internal static half fastAcosPolynomial(half a)
    {
        half p = -0.0254378h;
        return p * a + 0.0826909h;
    }

    internal static half asinPolynomial(half t)
    {
        half p = 0.0958848h;
        return horner(p, t, 0.164819h);
    }

    internal static half atanPolynomial<let Fast : bool>(half t)
    {
        if (Fast)
        {
            half p = -0.0450371h;
            p = p * t + 0.159645h;
            return p * t - 0.329210h;
        }
        half p = 0.0242753h;
        p = horner(p, t, -0.0944634h);
        p = horner(p, t, 0.188331h);
        return horner(p, t, -0.332744h);
    }
}

internal extension float : IDefaultMath
{
    internal static float arcConstant(float value, float x) { return value; }

    internal static float arcHalfPi() { return 1.57079632679f; }

    internal static float arcRoot(float t)
    {
        return sqrt(t);
    }

    internal static float fastAsinPolynomial(float s)
    {
        float p = -0.2001262953f;
        p = p * s + 0.4868433914f;
        p = p * s - 0.7332880933f;
        p = p * s + 0.7188901068f;
        return p * s - 0.8430855643f;
    }

    internal static float fastAcosPolynomial(float a)
    {
        float p = 0.01159416540f;
        p = p * a - 0.04098755238f;
        return p * a + 0.08751670482f;
    }

    internal static float asinPolynomial(float t)
    {
        float p = 0.04269031565f;
        p = horner(p, t, 0.02412029128f);
        p = horner(p, t, 0.04541004770f);
        p = horner(p, t, 0.07496605098f);
        return horner(p, t, 0.1666669255f);
    }

    internal static float atanPolynomial<let Fast : bool>(float t)
    {
        if (Fast)
        {
            float p = 0.02427526383f;
            p = p * t - 0.09446344084f;
            p = p * t + 0.1883307709f;
            return p * t - 0.3327444305f;
        }
        float p = -0.001787329276f;
        p = horner(p, t, 0.01101605602f);
        p = horner(p, t, -0.03164438793f);
        p = horner(p, t, 0.05874463255f);
        p = horner(p, t, -0.08470477546f);
        p = horner(p, t, 0.1098305257f);
        p = horner(p, t, -0.1427170661f);
        p = horner(p, t, 0.1999937935f);
        return horner(p, t, -0.3333332856f);
    }
}

internal extension double : IDefaultMath
{
    // On DX12 a packed DXBC double literal can read back as the wrong lane.
    // Force FXC to materialize it in a register. The comparisons straddle
    // an interior point of the reduced interval and cannot both hold.
    internal static double arcConstant(double value, double x)
    {
        __target_switch
        {
        case hlsl:
            uint lo, hi;
            asuint(value, lo, hi);
            uint zero = uint(float(x) < 0.125f) * uint(float(x) > 0.125f);
            return asdouble(lo + zero, hi);
        default:
            return value;
        }
    }

    internal static double arcHalfPi() { return 1.57079632679489661923L; }

    internal static double arcRoot(double t)
    {
        // Nonzero half-angle inputs are at least 2^-54. A float seed and
        // two Newton steps suffice even on targets without double sqrt.
        double s = double(sqrt(select(t == 0.0L, 1.0f, float(t))));
        double scale = double.arcConstant(0.5L, t);
        s = scale * (s + t / s);
        s = scale * (s + t / s);
        return select(t == 0.0L, 0.0L, s);
    }

    internal static double fastAsinPolynomial(double s)
    {
        double p = double.arcConstant(-0.0938852137494216449L, s);
        p = p * s + double.arcConstant(0.33690615921537815L, s);
        p = p * s + double.arcConstant(-0.617722746005849077L, s);
        p = p * s + double.arcConstant(0.757009411298514201L, s);
        p = p * s + double.arcConstant(-0.802635126914176957L, s);
        p = p * s + double.arcConstant(0.771086554115798241L, s);
        p = p * s + double.arcConstant(-0.805556758144157563L, s);
        p = p * s + double.arcConstant(0.727444012230758665L, s);
        return p * s + double.arcConstant(-0.84341879549140237L, s);
    }

    internal static double fastAcosPolynomial(double a)
    {
        double p = double.arcConstant(-0.000529101511233815067L, a);
        p = p * a + double.arcConstant(0.00305639208107267233L, a);
        p = p * a + double.arcConstant(-0.00841012919951020554L, a);
        p = p * a + double.arcConstant(0.0155082882305229355L, a);
        p = p * a + double.arcConstant(-0.0233699670192739605L, a);
        p = p * a + double.arcConstant(0.0334890453191402078L, a);
        p = p * a + double.arcConstant(-0.0507733169558316679L, a);
        return p * a + double.arcConstant(0.0890478529948124937L, a);
    }

    internal static double asinPolynomial(double t)
    {
        double p = double.arcConstant(0.0328534508199386267L, t);
        p = doubleStep(p, t, -0.0211109581690265272L);
        p = doubleStep(p, t, 0.0215910653111792781L);
        p = doubleStep(p, t, 0.00384380408393722332L);
        p = doubleStep(p, t, 0.0107175302126304652L);
        p = doubleStep(p, t, 0.0114152974244352682L);
        p = doubleStep(p, t, 0.0139781227208409279L);
        p = doubleStep(p, t, 0.0173518996532422635L);
        p = doubleStep(p, t, 0.0223721953012899036L);
        p = doubleStep(p, t, 0.0303819435386287857L);
        p = doubleStep(p, t, 0.0446428571546977911L);
        p = doubleStep(p, t, 0.0749999999999387233L);
        return doubleStep(p, t, 0.16666666666666672L);
    }

    internal static double atanPolynomial<let Fast : bool>(double t)
    {
        if (Fast)
        {
            double p = double.arcConstant(0.0011120798197042027L, t);
            p = p * t + double.arcConstant(-0.00739135650539302535L, t);
            p = p * t + double.arcConstant(0.0228909449057747457L, t);
            p = p * t + double.arcConstant(-0.0453589699438948373L, t);
            p = p * t + double.arcConstant(0.0680925019785866818L, t);
            p = p * t + double.arcConstant(-0.0885040838315382706L, t);
            p = p * t + double.arcConstant(0.110713945506188758L, t);
            p = p * t + double.arcConstant(-0.142822340503507403L, t);
            p = p * t + double.arcConstant(0.199998767786658349L, t);
            return p * t + double.arcConstant(-0.333333325815130892L, t);
        }
        double p = double.arcConstant(0.0000133376646705156962L, t);
        p = doubleStep(p, t, -0.000154341607683500257L);
        p = doubleStep(p, t, 0.000846564080949177281L);
        p = doubleStep(p, t, -0.00294362788871281679L);
        p = doubleStep(p, t, 0.00734262423178482796L);
        p = doubleStep(p, t, -0.014155043703650184L);
        p = doubleStep(p, t, 0.022309301427659905L);
        p = doubleStep(p, t, -0.0302148539783577399L);
        p = doubleStep(p, t, 0.0368694731950722544L);
        p = doubleStep(p, t, -0.0423198107443547859L);
        p = doubleStep(p, t, 0.0472786301324293456L);
        p = doubleStep(p, t, -0.0525535366953339585L);
        p = doubleStep(p, t, 0.0588098762157139137L);
        p = doubleStep(p, t, -0.066664896076585966L);
        p = doubleStep(p, t, 0.0769229133432658722L);
        p = doubleStep(p, t, -0.0909090807375585632L);
        p = doubleStep(p, t, 0.111111110720675681L);
        p = doubleStep(p, t, -0.142857142849136594L);
        p = doubleStep(p, t, 0.199999999999934168L);
        return doubleStep(p, t, -0.333333333333333242L);
    }
}

double doubleStep(double p, double t, double coefficient)
{
    return horner(p, t, double.arcConstant(coefficient, t));
}

T circular<T : __BuiltinFloatingPointType, let Cosine : bool>(T x)
    where T : IDefaultMath
{
    T a = abs(x);
    T scale = T.arcConstant(T(0.5), x);
    T two = T.arcConstant(T(2), x);
    bool outer = a > scale;
    T t = select(outer, (T.arcConstant(T(1), x) - a) * scale, a * a);
    T r = select(outer, T.arcRoot(t), a);
    T angle = horner(r * t, T.asinPolynomial(t), r);
    T halfPi = T.arcConstant(T.arcHalfPi(), x);
    if (Cosine)
    {
        T small = select(outer, two * angle, halfPi - angle);
        return select(x < T(0), two * halfPi - small, small);
    }
    T result = select(outer, halfPi - two * angle, angle);
    return select(x < T(0), -result, result);
}

T reducedAtan<T : __BuiltinFloatingPointType, let Fast : bool>(T ratio, bool swap)
    where T : IDefaultMath
{
    T t = ratio * ratio;
    T p = T.atanPolynomial<Fast>(t);
    T angle = Fast ? ratio * t * p + ratio : horner(ratio * t, p, ratio);
    T halfPi = T.arcConstant(T.arcHalfPi(), ratio);
    return select(swap, halfPi - angle, angle);
}

T unaryAtan<T : __BuiltinFloatingPointType, let Fast : bool>(T x)
    where T : IDefaultMath
{
    T a = abs(x);
    T one = T.arcConstant(T(1), x);
    bool swap = a > one;
    T angle = reducedAtan<T, Fast>(select(swap, one / a, a), swap);
    return select(x < T(0), -angle, angle);
}

T polar<T : __BuiltinFloatingPointType, let Fast : bool>(T y, T x)
    where T : IDefaultMath
{
    T a = abs(y);
    T b = abs(x);
    bool swap = a > b;
    // One vector select keeps FXC from emitting swapc with a negated source.
    // Selecting magnitudes here can turn into min/max and lose a NaN on DX12.
    vector<T, 2> pair = select(swap, vector<T, 2>(x, y), vector<T, 2>(y, x));
    // Equal magnitudes include two infinities. Choose zero at the origin.
    T ratio = select(a == b, select(a == T(0), T(0), T.arcConstant(T(1), a + b)),
                     abs(pair.x / pair.y));
    T angle = reducedAtan<T, Fast>(ratio, swap);
    T pi = T.arcConstant(T(2), ratio) * T.arcConstant(T.arcHalfPi(), ratio);
    angle = select(x < T(0), pi - angle, angle);
    return select(y < T(0), -angle, angle);
}

[OverloadRank(10)]
public T asin<T : __BuiltinFloatingPointType>(T x) where T : IDefaultMath
{
    return circular<T, false>(x);
}

[OverloadRank(10)]
public vector<T, N> asin<T : __BuiltinFloatingPointType, let N : int>(vector<T, N> x)
    where T : IDefaultMath
{
    vector<T, N> result;
    [ForceUnroll] for (int i = 0; i < N; ++i)
        result[i] = asin(x[i]);
    return result;
}

[OverloadRank(10)]
public T acos<T : __BuiltinFloatingPointType>(T x) where T : IDefaultMath
{
    return circular<T, true>(x);
}

[OverloadRank(10)]
public vector<T, N> acos<T : __BuiltinFloatingPointType, let N : int>(vector<T, N> x)
    where T : IDefaultMath
{
    vector<T, N> result;
    [ForceUnroll] for (int i = 0; i < N; ++i)
        result[i] = acos(x[i]);
    return result;
}

[OverloadRank(10)]
public T atan<T : __BuiltinFloatingPointType>(T x) where T : IDefaultMath
{
    return unaryAtan<T, false>(x);
}

[OverloadRank(10)]
public vector<T, N> atan<T : __BuiltinFloatingPointType, let N : int>(vector<T, N> x)
    where T : IDefaultMath
{
    vector<T, N> result;
    [ForceUnroll] for (int i = 0; i < N; ++i)
        result[i] = atan(x[i]);
    return result;
}

[OverloadRank(10)]
public T atan2<T : __BuiltinFloatingPointType>(T y, T x) where T : IDefaultMath
{
    return polar<T, false>(y, x);
}

[OverloadRank(10)]
public vector<T, N> atan2<T : __BuiltinFloatingPointType, let N : int>(vector<T, N> y, vector<T, N> x)
    where T : IDefaultMath
{
    vector<T, N> result;
    [ForceUnroll] for (int i = 0; i < N; ++i)
        result[i] = atan2(y[i], x[i]);
    return result;
}

// Remez exchange on a grid spaced 1/8192, solving the alternation
// equations at 60 decimal digits for minimum absolute angular error.
// With a = abs(x), s = sqrt(1-a), h = pi/2, fit P and Q in
//   asin(a) ~ a * (1 + (1-s) * (h-1 + s*P(s)))
//   acos(a) ~ s * (h + a * (h/2-1 + a*Q(a))).
// The leading x keeps even tiny angles and fixes the slope at zero.
public T fast_asin<T : __BuiltinFloatingPointType>(T x) where T : IDefaultMath
{
    T one = T.arcConstant(T(1), x);
    T s = T.arcRoot(one - abs(x));
    T q = T.fastAsinPolynomial(s) * s + (T.arcConstant(T.arcHalfPi(), x) - one);
    return x * (one + (one - s) * q);
}

public vector<T, N> fast_asin<T : __BuiltinFloatingPointType, let N : int>(vector<T, N> x)
    where T : IDefaultMath
{
    vector<T, N> result;
    [ForceUnroll] for (int i = 0; i < N; ++i)
        result[i] = fast_asin(x[i]);
    return result;
}

public T fast_acos<T : __BuiltinFloatingPointType>(T x) where T : IDefaultMath
{
    T a = abs(x);
    T one = T.arcConstant(T(1), x);
    T halfPi = T.arcConstant(T.arcHalfPi(), x);
    T slope = T.arcConstant(T(0.5), x) * halfPi - one;
    T q = (T.fastAcosPolynomial(a) * a + slope) * a + halfPi;
    T angle = T.arcRoot(one - a) * q;
    return select(x < T(0), T.arcConstant(T(2), x) * halfPi - angle, angle);
}

public vector<T, N> fast_acos<T : __BuiltinFloatingPointType, let N : int>(vector<T, N> x)
    where T : IDefaultMath
{
    vector<T, N> result;
    [ForceUnroll] for (int i = 0; i < N; ++i)
        result[i] = fast_acos(x[i]);
    return result;
}

public T fast_atan<T : __BuiltinFloatingPointType>(T x) where T : IDefaultMath
{
    return unaryAtan<T, true>(x);
}

public vector<T, N> fast_atan<T : __BuiltinFloatingPointType, let N : int>(vector<T, N> x)
    where T : IDefaultMath
{
    vector<T, N> result;
    [ForceUnroll] for (int i = 0; i < N; ++i)
        result[i] = fast_atan(x[i]);
    return result;
}

public T fast_atan2<T : __BuiltinFloatingPointType>(T y, T x) where T : IDefaultMath
{
    return polar<T, true>(y, x);
}

public vector<T, N> fast_atan2<T : __BuiltinFloatingPointType, let N : int>(vector<T, N> y, vector<T, N> x)
    where T : IDefaultMath
{
    vector<T, N> result;
    [ForceUnroll] for (int i = 0; i < N; ++i)
        result[i] = fast_atan2(y[i], x[i]);
    return result;
}
